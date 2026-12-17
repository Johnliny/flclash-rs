//! Integration tests for the profile flows owned by core-data (B):
//! validation through the core RPCs, add/refresh/save, subscription fetching
//! against a scripted local HTTP server, and atomic config/profile writes.
//!
//! All core RPCs go through [`MockCoreApi`], which implements the same
//! [`CoreApi`] trait as the real IPC client and replies with the wire shapes
//! observed from the Concord server (`config.validate`,
//! `config.decrypt`, `convert.subscription`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use flclash_core::ipc::CoreApi;
use flclash_core::model::*;
use flclash_core::paths::Paths;
use flclash_core::profile::{
    self, ConfigBuilder, ProfileIssue, DEFAULT_USER_AGENT,
};
use flclash_core::store::Store;
use flclash_core::CoreError;

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct Fixture {
    _tmp: tempfile::TempDir,
    paths: Paths,
    store: Store,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let paths = Paths::discover().with_data_dir(&data_dir);
    // Create only the directories the profile flows use; `ensure_dirs` would
    // also create the real ~/.config and ~/.cache directories.
    std::fs::create_dir_all(&paths.profiles_dir).unwrap();
    std::fs::create_dir_all(&paths.home_dir).unwrap();
    let store = Store::open(&paths.database_path).unwrap();
    Fixture {
        _tmp: tmp,
        paths,
        store,
    }
}

const VALID_YAML: &str = "mixed-port: 7890\nproxies:\n  - name: p1\n    type: ss\n    server: 1.2.3.4\n    port: 443\n    cipher: aes-128-gcm\n    password: pw\n";
const VALID_YAML_2: &str = "proxies:\n  - name: p2\n    type: ss\n    server: 5.6.7.8\n    port: 443\n    cipher: aes-128-gcm\n    password: pw\ntcp-concurrent: true\n";
const INVALID_YAML: &str = "proxies: [unclosed\n";
const SHARE_LINKS: &str = "ss://YWVzLTEyOC1nY206cGFzcw@1.2.3.4:443#hk\nss://YWVzLTEyOC1nY206cGFzcw@5.6.7.8:443#us\n";
const AGE_ARMOR: &str = "-----BEGIN AGE ENCRYPTED FILE-----\nYWdlLWVuY3J5cHRpb24ub3JnL3YxCgpBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQQo=\n-----END AGE ENCRYPTED FILE-----\n";
const AGE_SECRET: &str = "AGE-SECRET-KEY-1TEST";
const NO_HEADERS: &[(&str, &str)] = &[];
const CD_FILENAME: &str = "attachment; filename=\"Shark Cloud.yaml\"; filename*=UTF-8''Shark%20Cloud.yaml";

// ---------------------------------------------------------------------------
// Mock CoreApi
// ---------------------------------------------------------------------------

type Handler = Box<dyn Fn(&Value) -> Result<Value, CoreError> + Send + Sync>;

struct MockCoreApi {
    calls: Mutex<Vec<(String, Value)>>,
    validate: Handler,
    decrypt: Handler,
    convert: Handler,
}

fn staged_path(params: &Value) -> Result<PathBuf, CoreError> {
    params
        .get("profile")
        .and_then(|profile| profile.get("path"))
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| CoreError::Core("mock: missing profile.path".to_string()))
}

fn read_staged(params: &Value) -> Result<String, CoreError> {
    let path = staged_path(params)?;
    std::fs::read_to_string(&path)
        .map_err(|err| CoreError::Core(format!("mock: cannot read {}: {err}", path.display())))
}

/// Default `config.validate`: a YAML mapping containing `proxies` or `rules`
/// is valid; anything else reports an issue. The `MOCK_ISSUE` marker forces a
/// specific issue message.
fn default_validate(params: &Value) -> Result<Value, CoreError> {
    let text = read_staged(params)?;
    if let Some(message) = text.lines().find_map(|line| {
        line.trim()
            .strip_prefix("# MOCK_ISSUE:")
            .map(|issue| issue.trim().to_string())
    }) {
        return Ok(json!({"issues": [{"message": message, "type": "mock"}]}));
    }
    let parsed: Result<serde_yaml::Value, _> = serde_yaml::from_str(&text);
    let valid = parsed
        .ok()
        .and_then(|value| value.as_mapping().cloned())
        .map(|mapping| mapping.contains_key("proxies") || mapping.contains_key("rules"))
        .unwrap_or(false);
    if valid {
        Ok(json!({"issues": []}))
    } else {
        Ok(json!({"issues": [{"message": "mock: profile failed validation", "type": "yaml"}]}))
    }
}

/// Default `config.decrypt`: only the test secret decrypts AGE_ARMOR into a
/// valid YAML document, returned inline (`{"text": ...}`).
fn default_decrypt(params: &Value) -> Result<Value, CoreError> {
    let text = read_staged(params)?;
    let key = params.get("key").and_then(Value::as_str).unwrap_or("");
    if !text.starts_with("-----BEGIN AGE ENCRYPTED FILE-----") {
        return Err(CoreError::rpc(-32602, "mock: not an age-encrypted file"));
    }
    if key != AGE_SECRET {
        return Err(CoreError::rpc(
            -32000,
            "mock: decryption failed: no identity matched any of the recipients",
        ));
    }
    Ok(json!({
        "text": "proxies:\n  - name: decrypted\n    type: ss\n    server: 10.0.0.1\n    port: 443\n    cipher: aes-128-gcm\n    password: pw\n",
        "file": null,
        "size": null,
    }))
}

/// Default `convert.subscription`: a file containing share links converts to a
/// proxy list; anything else is an RPC error (as the real core does for plain
/// YAML).
fn default_convert(params: &Value) -> Result<Value, CoreError> {
    let text = read_staged(params)?;
    let mut proxies = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if !["ss://", "ssr://", "vmess://", "vless://", "trojan://", "hysteria2://", "tuic://"]
            .iter()
            .any(|scheme| line.starts_with(scheme))
        {
            continue;
        }
        let name = line.split('#').nth(1).unwrap_or("node");
        proxies.push(json!({
            "name": name,
            "type": "ss",
            "server": "1.2.3.4",
            "port": 443,
            "cipher": "aes-128-gcm",
            "password": "pw",
        }));
    }
    if proxies.is_empty() {
        return Err(CoreError::rpc(-32000, "mock: not a share-link list"));
    }
    Ok(json!({ "proxies": proxies }))
}

impl MockCoreApi {
    fn new() -> MockCoreApi {
        MockCoreApi {
            calls: Mutex::new(Vec::new()),
            validate: Box::new(default_validate),
            decrypt: Box::new(default_decrypt),
            convert: Box::new(default_convert),
        }
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }

    fn methods(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .map(|(method, _)| method)
            .collect()
    }

    /// Stage paths passed to the most recent call of `method`.
    fn paths_for(&self, method: &str) -> Vec<PathBuf> {
        self.calls()
            .into_iter()
            .filter(|(name, _)| name == method)
            .map(|(_, params)| staged_path(&params).unwrap())
            .collect()
    }
}

#[async_trait]
impl CoreApi for MockCoreApi {
    async fn rpc(&self, method: &str, params: Value) -> Result<Value, CoreError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        match method {
            "config.validate" => (self.validate)(&params),
            "config.decrypt" => (self.decrypt)(&params),
            "convert.subscription" => (self.convert)(&params),
            other => Err(CoreError::Core(format!("mock: unexpected RPC {other}"))),
        }
    }
}

fn parse_yaml(text: &str) -> serde_yaml::Value {
    serde_yaml::from_str(text).unwrap()
}

fn proxy_names(text: &str) -> Vec<String> {
    parse_yaml(text)
        .get("proxies")
        .and_then(serde_yaml::Value::as_sequence)
        .map(|proxies| {
            proxies
                .iter()
                .map(|proxy| {
                    proxy
                        .get("name")
                        .and_then(serde_yaml::Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn profile_files_in(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

// ---------------------------------------------------------------------------
// Scripted HTTP server for subscription tests
// ---------------------------------------------------------------------------

struct ResponseSpec {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl ResponseSpec {
    fn ok(headers: &[(&str, &str)], body: impl Into<Vec<u8>>) -> ResponseSpec {
        ResponseSpec {
            status: 200,
            reason: "OK",
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: body.into(),
        }
    }

    fn redirect(location: &str) -> ResponseSpec {
        ResponseSpec {
            status: 302,
            reason: "Found",
            headers: vec![("Location".to_string(), location.to_string())],
            body: Vec::new(),
        }
    }

    fn status(status: u16, reason: &'static str, body: impl Into<Vec<u8>>) -> ResponseSpec {
        ResponseSpec {
            status,
            reason,
            headers: Vec::new(),
            body: body.into(),
        }
    }
}

struct ScriptedServer {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
    task: JoinHandle<()>,
}

impl ScriptedServer {
    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn user_agents(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|request| header_of(request, "user-agent").unwrap_or_default())
            .collect()
    }

    async fn finish(self) {
        // The server stops after the scripted responses are served.
        let _ = tokio::time::timeout(Duration::from_secs(2), self.task).await;
    }
}

fn header_of(request: &str, name: &str) -> Option<String> {
    request.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().to_string())
    })
}

fn request_target(request: &str) -> String {
    request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or_default()
        .to_string()
}

async fn scripted_server(responses: Vec<ResponseSpec>) -> ScriptedServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let requests_for_task = requests.clone();
    let task = tokio::spawn(async move {
        for spec in responses {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
                if buffer.len() > 64 * 1024 {
                    break;
                }
            }
            requests_for_task
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buffer).into_owned());
            let mut head = format!("HTTP/1.1 {} {}\r\n", spec.status, spec.reason);
            for (name, value) in &spec.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n",
                spec.body.len()
            ));
            let mut response = head.into_bytes();
            response.extend_from_slice(&spec.body);
            let _ = stream.write_all(&response).await;
            let _ = stream.shutdown().await;
        }
    });
    ScriptedServer {
        base: format!("http://{addr}"),
        requests,
        task,
    }
}

fn gzip(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

// ---------------------------------------------------------------------------
// prepare_profile_file / validate_yaml_content
// ---------------------------------------------------------------------------

#[tokio::test]
async fn prepare_accepts_valid_plain_yaml() {
    let f = fixture();
    let api = MockCoreApi::new();
    let file = f.paths.profile_file(1);
    std::fs::write(&file, VALID_YAML).unwrap();

    let issue = profile::prepare_profile_file(&api, &f.paths, &file, None)
        .await
        .unwrap();
    assert_eq!(issue, None);
    assert_eq!(api.methods(), vec!["config.validate"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), VALID_YAML);

    // The profile was staged inside the core home so an elevated core can read
    // it, and the staging file was cleaned up afterwards.
    let staged = api.paths_for("config.validate");
    assert_eq!(staged.len(), 1);
    assert!(staged[0].starts_with(f.paths.home_dir.join("temp")), "staged at {}", staged[0].display());
    assert!(!staged[0].exists(), "staging file was not cleaned up");
}

#[tokio::test]
async fn prepare_returns_first_issue_for_invalid_yaml() {
    let f = fixture();
    let api = MockCoreApi::new();
    let file = f.paths.profile_file(1);
    std::fs::write(&file, INVALID_YAML).unwrap();

    let issue = profile::prepare_profile_file(&api, &f.paths, &file, None)
        .await
        .unwrap();
    assert_eq!(issue.as_deref(), Some("mock: profile failed validation"));
    // convert.subscription was attempted (share-link fallback) and failed, so
    // the validation issue is what is returned; the file is left untouched.
    assert_eq!(api.methods(), vec!["config.validate", "convert.subscription"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), INVALID_YAML);
}

#[tokio::test]
async fn prepare_uses_first_issue_message_from_core() {
    let f = fixture();
    let mut api = MockCoreApi::new();
    api.validate = Box::new(|params| {
        // `issues[0].message` is the documented shape; also exercise an issue
        // object with extra fields.
        let path = staged_path(params)?;
        assert!(path.is_file());
        Ok(json!({
            "issues": [
                {"message": "yaml: line 2: did not find expected key", "type": "yaml", "index": 2},
                {"message": "second issue", "type": "yaml", "index": 3},
            ]
        }))
    });
    let file = f.paths.profile_file(1);
    std::fs::write(&file, VALID_YAML).unwrap();
    let issue = profile::prepare_profile_file(&api, &f.paths, &file, None)
        .await
        .unwrap();
    assert_eq!(
        issue.as_deref(),
        Some("yaml: line 2: did not find expected key")
    );
}

#[tokio::test]
async fn prepare_converts_share_links_and_rewrites_file() {
    let f = fixture();
    let api = MockCoreApi::new();
    let file = f.paths.profile_file(1);
    std::fs::write(&file, SHARE_LINKS).unwrap();

    let issue = profile::prepare_profile_file(&api, &f.paths, &file, None)
        .await
        .unwrap();
    assert_eq!(issue, None);
    assert_eq!(
        api.methods(),
        vec![
            "config.validate",
            "convert.subscription",
            "config.validate"
        ]
    );
    // convert.subscription is given {"profile": {"path": <staged>}} and the
    // second validation runs on the rewritten proxies document.
    let convert_params = api
        .calls()
        .into_iter()
        .find(|(method, _)| method == "convert.subscription")
        .unwrap()
        .1;
    assert!(convert_params["profile"]["path"].as_str().unwrap().starts_with(&*f.paths.home_dir.to_string_lossy()));

    let rewritten = std::fs::read_to_string(&file).unwrap();
    assert_eq!(proxy_names(&rewritten), vec!["hk", "us"]);
    // The rewritten file is valid YAML with only the converted proxy list.
    let parsed = parse_yaml(&rewritten);
    assert!(parsed.get("proxies").is_some());
    assert_eq!(parsed.get("name"), None);
}

#[tokio::test]
async fn prepare_rejects_empty_conversion_result() {
    let f = fixture();
    let mut api = MockCoreApi::new();
    api.convert = Box::new(|_| Ok(json!({ "proxies": [] })));
    let file = f.paths.profile_file(1);
    std::fs::write(&file, INVALID_YAML).unwrap();

    let issue = profile::prepare_profile_file(&api, &f.paths, &file, None)
        .await
        .unwrap();
    assert_eq!(issue.as_deref(), Some("mock: profile failed validation"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), INVALID_YAML);
}

#[tokio::test]
async fn prepare_decrypts_age_file_with_secret() {
    let f = fixture();
    let api = MockCoreApi::new();
    let file = f.paths.profile_file(1);
    std::fs::write(&file, AGE_ARMOR).unwrap();

    let issue = profile::prepare_profile_file(&api, &f.paths, &file, Some(AGE_SECRET))
        .await
        .unwrap();
    assert_eq!(issue, None);
    assert_eq!(api.methods(), vec!["config.decrypt", "config.validate"]);
    let decrypt_params = &api.calls()[0].1;
    assert_eq!(decrypt_params["key"], json!(AGE_SECRET));
    assert_eq!(decrypt_params["output"], json!({"inline": true}));
    assert!(decrypt_params["profile"]["path"].as_str().unwrap().ends_with(".yaml"));

    // The file was rewritten with the decrypted plaintext.
    let stored = std::fs::read_to_string(&file).unwrap();
    assert_eq!(proxy_names(&stored), vec!["decrypted"]);
    assert!(!stored.starts_with("-----BEGIN AGE"));
}

#[tokio::test]
async fn prepare_age_without_secret_is_an_error() {
    let f = fixture();
    let api = MockCoreApi::new();
    let file = f.paths.profile_file(1);
    std::fs::write(&file, AGE_ARMOR).unwrap();

    let err = profile::prepare_profile_file(&api, &f.paths, &file, None)
        .await
        .unwrap_err();
    match err {
        CoreError::InvalidConfig(message) => {
            assert!(message.contains("age-encrypted"), "message: {message}");
            assert!(message.contains("secret"), "message: {message}");
        }
        other => panic!("expected InvalidConfig, got {other:?}"),
    }
    assert!(api.calls().is_empty(), "no RPC should be issued without a secret");
    // The encrypted file is untouched.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), AGE_ARMOR);
}

#[tokio::test]
async fn prepare_age_with_wrong_secret_propagates_rpc_error() {
    let f = fixture();
    let api = MockCoreApi::new();
    let file = f.paths.profile_file(1);
    std::fs::write(&file, AGE_ARMOR).unwrap();

    let err = profile::prepare_profile_file(&api, &f.paths, &file, Some("AGE-SECRET-KEY-WRONG"))
        .await
        .unwrap_err();
    match err {
        CoreError::Rpc { code, message } => {
            assert_eq!(code, -32000);
            assert!(message.contains("decryption failed"), "message: {message}");
        }
        other => panic!("expected Rpc, got {other:?}"),
    }
    assert_eq!(api.methods(), vec!["config.decrypt"]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), AGE_ARMOR);
}

#[tokio::test]
async fn validate_yaml_content_does_not_leave_temp_files() {
    let f = fixture();
    let api = MockCoreApi::new();

    assert_eq!(
        profile::validate_yaml_content(&api, &f.paths, VALID_YAML)
            .await
            .unwrap(),
        None
    );
    assert_eq!(api.methods(), vec!["config.validate"]);

    let issue = profile::validate_yaml_content(&api, &f.paths, INVALID_YAML)
        .await
        .unwrap();
    assert_eq!(issue.as_deref(), Some("mock: profile failed validation"));

    // Share links are accepted after conversion; the temporary file is gone.
    assert_eq!(
        profile::validate_yaml_content(&api, &f.paths, SHARE_LINKS)
            .await
            .unwrap(),
        None
    );
    assert!(profile_files_in(&f.paths.profiles_dir).is_empty());
    assert!(
        profile_files_in(&f.paths.home_dir.join("temp")).is_empty(),
        "staged temp files should be cleaned up"
    );
}

// ---------------------------------------------------------------------------
// add_custom_profile / add_file_profile / save_profile_content
// ---------------------------------------------------------------------------

#[tokio::test]
async fn add_custom_profile_validates_and_saves() {
    let f = fixture();
    let api = MockCoreApi::new();

    let profile = profile::add_custom_profile(&api, &f.paths, &f.store, "  My Custom  ", VALID_YAML)
        .await
        .unwrap();
    assert_eq!(profile.id, 1);
    assert_eq!(profile.label, "My Custom");
    assert_eq!(profile.kind, ProfileType::Custom);
    assert!(profile.last_update > 0);
    assert_eq!(profile.order, 0);
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(profile.id)).unwrap(),
        VALID_YAML
    );
    assert_eq!(f.store.get_profile(1).unwrap().unwrap(), profile);
    assert_eq!(f.store.list_profiles().unwrap().len(), 1);
    assert_eq!(api.methods(), vec!["config.validate"]);
    // Only profiles/<id>.yaml remains (no temp files).
    assert_eq!(profile_files_in(&f.paths.profiles_dir), vec!["1.yaml"]);
}

#[tokio::test]
async fn add_custom_profile_rejects_invalid_content_without_side_effects() {
    let f = fixture();
    let api = MockCoreApi::new();

    let err = profile::add_custom_profile(&api, &f.paths, &f.store, "Bad", INVALID_YAML)
        .await
        .unwrap_err();
    match err {
        CoreError::InvalidConfig(message) => {
            assert_eq!(message, "mock: profile failed validation")
        }
        other => panic!("expected InvalidConfig, got {other:?}"),
    }
    assert!(f.store.list_profiles().unwrap().is_empty());
    assert!(f.store.is_first_run().unwrap());
    assert!(profile_files_in(&f.paths.profiles_dir).is_empty());
    // The next successful add still gets id 1.
    let profile = profile::add_custom_profile(&api, &f.paths, &f.store, "", VALID_YAML)
        .await
        .unwrap();
    assert_eq!(profile.id, 1);
    assert_eq!(profile.label, "Custom profile");
}

#[tokio::test]
async fn add_custom_profile_converts_share_links() {
    let f = fixture();
    let api = MockCoreApi::new();

    let profile = profile::add_custom_profile(&api, &f.paths, &f.store, "Links", SHARE_LINKS)
        .await
        .unwrap();
    assert_eq!(profile.kind, ProfileType::Custom);
    let stored = std::fs::read_to_string(f.paths.profile_file(profile.id)).unwrap();
    assert_eq!(proxy_names(&stored), vec!["hk", "us"]);
    assert_eq!(
        api.methods(),
        vec![
            "config.validate",
            "convert.subscription",
            "config.validate"
        ]
    );
}

#[tokio::test]
async fn add_file_profile_validates_and_saves_bytes() {
    let f = fixture();
    let api = MockCoreApi::new();

    let profile = profile::add_file_profile(
        &api,
        &f.paths,
        &f.store,
        "  Local  ",
        VALID_YAML.as_bytes().to_vec(),
    )
    .await
    .unwrap();
    assert_eq!(profile.kind, ProfileType::File);
    assert_eq!(profile.label, "Local");
    assert_eq!(profile.id, 1);
    assert!(profile.auto_update == false && profile.url.is_empty());
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(1)).unwrap(),
        VALID_YAML
    );

    // Empty label gets a sensible default; ids keep increasing.
    let second = profile::add_file_profile(
        &api,
        &f.paths,
        &f.store,
        "   ",
        VALID_YAML_2.as_bytes().to_vec(),
    )
    .await
    .unwrap();
    assert_eq!(second.id, 2);
    assert_eq!(second.label, "Local profile");

    // Share-link bytes are converted before saving.
    let third = profile::add_file_profile(
        &api,
        &f.paths,
        &f.store,
        "Links",
        SHARE_LINKS.as_bytes().to_vec(),
    )
    .await
    .unwrap();
    assert_eq!(
        proxy_names(&std::fs::read_to_string(f.paths.profile_file(third.id)).unwrap()),
        vec!["hk", "us"]
    );
}

#[tokio::test]
async fn add_file_profile_rejects_invalid_bytes() {
    let f = fixture();
    let api = MockCoreApi::new();

    let err = profile::add_file_profile(
        &api,
        &f.paths,
        &f.store,
        "Bad",
        INVALID_YAML.as_bytes().to_vec(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, CoreError::InvalidConfig(_)));
    assert!(f.store.list_profiles().unwrap().is_empty());
    assert!(profile_files_in(&f.paths.profiles_dir).is_empty());

    // Age-encrypted uploads cannot be decrypted (no key is known yet).
    let err = profile::add_file_profile(
        &api,
        &f.paths,
        &f.store,
        "Encrypted",
        AGE_ARMOR.as_bytes().to_vec(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, CoreError::InvalidConfig(ref message) if message.contains("age-encrypted")));
    assert!(f.store.list_profiles().unwrap().is_empty());
}

#[tokio::test]
async fn save_profile_content_updates_file_and_keeps_metadata() {
    let f = fixture();
    let api = MockCoreApi::new();
    let created =
        profile::add_custom_profile(&api, &f.paths, &f.store, "Keep Me", VALID_YAML)
            .await
            .unwrap();
    // Give the profile distinctive metadata that must survive the save.
    f.store
        .update_profile(created.id, |profile| {
            profile.last_update = 111;
            profile.order = 7;
            profile.selected_map.insert("G".to_string(), "p1".to_string());
            profile.unfold_set.push("G".to_string());
            profile.age_secret_key = Some(AGE_SECRET.to_string());
        })
        .unwrap();
    let before = f.store.get_profile(created.id).unwrap().unwrap();

    let saved = profile::save_profile_content(&api, &f.paths, &f.store, created.id, VALID_YAML_2)
        .await
        .unwrap();
    assert_eq!(saved.id, created.id);
    assert_eq!(saved.kind, ProfileType::Custom);
    assert_eq!(saved.label, "Keep Me");
    assert_eq!(saved.order, 7);
    assert_eq!(saved.selected_map, before.selected_map);
    assert_eq!(saved.unfold_set, before.unfold_set);
    assert_eq!(saved.age_secret_key, before.age_secret_key);
    assert!(saved.last_update > 111, "last_update should be refreshed");
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(created.id)).unwrap(),
        VALID_YAML_2
    );
    assert_eq!(f.store.get_profile(created.id).unwrap().unwrap(), saved);
}

#[tokio::test]
async fn save_profile_content_rejects_invalid_and_keeps_old_file() {
    let f = fixture();
    let api = MockCoreApi::new();
    let created =
        profile::add_custom_profile(&api, &f.paths, &f.store, "Keep", VALID_YAML)
            .await
            .unwrap();
    f.store
        .update_profile(created.id, |profile| profile.last_update = 111)
        .unwrap();

    let err = profile::save_profile_content(&api, &f.paths, &f.store, created.id, INVALID_YAML)
        .await
        .unwrap_err();
    match err {
        CoreError::InvalidConfig(message) => {
            assert_eq!(message, "mock: profile failed validation")
        }
        other => panic!("expected InvalidConfig, got {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(created.id)).unwrap(),
        VALID_YAML
    );
    let after = f.store.get_profile(created.id).unwrap().unwrap();
    assert_eq!(after.last_update, 111);
    assert_eq!(after.label, "Keep");
}

#[tokio::test]
async fn save_profile_content_reports_missing_profile() {
    let f = fixture();
    let api = MockCoreApi::new();
    let err = profile::save_profile_content(&api, &f.paths, &f.store, 999, VALID_YAML)
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::NotFound(ref id) if id.contains("999")));
    // No RPC is issued for a missing profile and no file is left behind.
    assert!(api.calls().is_empty());
    assert!(profile_files_in(&f.paths.profiles_dir).is_empty());
}

#[tokio::test]
async fn save_profile_content_decrypts_age_with_profile_secret() {
    let f = fixture();
    let api = MockCoreApi::new();
    // A profile that already has an age secret key can accept encrypted content.
    let mut profile = Profile::new_custom("Encrypted", VALID_YAML);
    profile.id = 10;
    profile.age_secret_key = Some(AGE_SECRET.to_string());
    f.store.upsert_profile(&profile).unwrap();
    std::fs::write(f.paths.profile_file(10), VALID_YAML).unwrap();

    let saved =
        profile::save_profile_content(&api, &f.paths, &f.store, 10, AGE_ARMOR)
            .await
            .unwrap();
    assert_eq!(saved.id, 10);
    assert_eq!(saved.age_secret_key.as_deref(), Some(AGE_SECRET));
    assert_eq!(
        api.methods(),
        vec!["config.decrypt", "config.validate"]
    );
    let stored = std::fs::read_to_string(f.paths.profile_file(10)).unwrap();
    assert_eq!(proxy_names(&stored), vec!["decrypted"]);
    assert!(!stored.starts_with("-----BEGIN AGE"));
}

// ---------------------------------------------------------------------------
// fetch_subscription
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fetch_subscription_parses_headers_and_body() {
    let server = scripted_server(vec![ResponseSpec::ok(
        &[
            ("Content-Disposition", CD_FILENAME),
            (
                "Subscription-Userinfo",
                "upload=10; download=20; total=30; expire=40",
            ),
        ],
        VALID_YAML.as_bytes(),
    )])
    .await;

    let fetched = profile::fetch_subscription(
        &server.url("/sub"),
        &["CustomUA/1.0".to_string(), "SecondUA/2.0".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(fetched.bytes, VALID_YAML.as_bytes());
    assert_eq!(fetched.filename.as_deref(), Some("Shark Cloud.yaml"));
    let info = fetched.info.as_ref().unwrap();
    assert_eq!(
        (info.upload, info.download, info.total, info.expire),
        (10, 20, 30, 40)
    );
    // Convenience accessors mirror the public fields.
    assert_eq!(fetched.filename(), fetched.filename);
    assert_eq!(fetched.info(), fetched.info);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(request_target(&requests[0]), "/sub");
    // Only the first configured user agent is used.
    assert_eq!(header_of(&requests[0], "user-agent").as_deref(), Some("CustomUA/1.0"));
    server.finish().await;
}

#[tokio::test]
async fn fetch_subscription_falls_back_to_default_user_agent() {
    let server = scripted_server(vec![ResponseSpec::ok(NO_HEADERS, b"proxies: []\n".to_vec())]).await;
    let fetched = profile::fetch_subscription(&server.url("/x"), &[])
        .await
        .unwrap();
    assert_eq!(fetched.bytes, b"proxies: []\n");
    assert_eq!(fetched.filename, None);
    assert_eq!(fetched.info, None);
    let requests = server.requests();
    assert_eq!(
        header_of(&requests[0], "user-agent").as_deref(),
        Some(DEFAULT_USER_AGENT)
    );
    server.finish().await;
}

#[tokio::test]
async fn fetch_subscription_skips_empty_user_agents_and_follows_redirects() {
    let server = scripted_server(vec![
        ResponseSpec::redirect("/final"),
        ResponseSpec::ok(&[("Content-Disposition", "attachment; filename=\"Final.yml\"")], b"proxies: []\n".to_vec()),
    ])
    .await;
    let fetched = profile::fetch_subscription(
        &server.url("/start"),
        &["   ".to_string(), "RealUA/3.0".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(fetched.bytes, b"proxies: []\n");
    assert_eq!(fetched.filename.as_deref(), Some("Final.yml"));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(request_target(&requests[0]), "/start");
    assert_eq!(request_target(&requests[1]), "/final");
    assert_eq!(header_of(&requests[1], "user-agent").as_deref(), Some("RealUA/3.0"));
    server.finish().await;
}

#[tokio::test]
async fn fetch_subscription_sends_basic_auth_and_strips_url_credentials() {
    let server = scripted_server(vec![ResponseSpec::ok(NO_HEADERS, b"proxies: []\n".to_vec())]).await;
    let url = server.base.replacen("http://", "http://user:pass@", 1) + "/auth";
    profile::fetch_subscription(&url, &["UA/1".to_string()])
        .await
        .unwrap();
    let requests = server.requests();
    assert_eq!(request_target(&requests[0]), "/auth");
    // base64("user:pass") == "dXNlcjpwYXNz"
    assert_eq!(
        header_of(&requests[0], "authorization").as_deref(),
        Some("Basic dXNlcjpwYXNz")
    );
    server.finish().await;
}

#[tokio::test]
async fn fetch_subscription_reports_http_errors() {
    let server = scripted_server(vec![ResponseSpec::status(404, "Not Found", b"nope".to_vec())]).await;
    let err = profile::fetch_subscription(&server.url("/missing"), &[])
        .await
        .unwrap_err();
    match err {
        CoreError::Http(message) => {
            assert!(message.contains("404"), "message: {message}");
        }
        other => panic!("expected Http, got {other:?}"),
    }
    server.finish().await;
}

#[tokio::test]
async fn fetch_subscription_rejects_invalid_url_without_network() {
    let err = profile::fetch_subscription("not a url", &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidConfig(ref message) if message.contains("invalid subscription URL")));
}

// ---------------------------------------------------------------------------
// add_url_profile / refresh_url_profile
// ---------------------------------------------------------------------------

#[tokio::test]
async fn add_url_profile_fetches_validates_and_saves() {
    let f = fixture();
    let api = MockCoreApi::new();
    // Unlabeled gzip body (no Content-Encoding header) must be decompressed by
    // `decompress_unlabeled`; the file name comes from Content-Disposition.
    let gz = gzip(VALID_YAML.as_bytes());
    let server = scripted_server(vec![ResponseSpec::ok(
        &[
            ("Content-Disposition", CD_FILENAME),
            (
                "Subscription-Userinfo",
                "upload=1; download=2; total=3; expire=4",
            ),
        ],
        gz,
    )])
    .await;
    let url = server.url("/sub");

    let created = profile::add_url_profile(
        &api,
        &f.paths,
        &f.store,
        "",
        &url,
        &["CustomUA/1.0".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(created.id, 1);
    assert_eq!(created.kind, ProfileType::Url);
    // Empty label falls back to the Content-Disposition file name.
    assert_eq!(created.label, "Shark Cloud.yaml");
    assert_eq!(created.url, url);
    assert!(created.auto_update);
    assert_eq!(created.auto_update_interval_ms, 86_400_000);
    assert!(created.last_update > 0);
    let info = created.subscription_info.as_ref().unwrap();
    assert_eq!(
        (info.upload, info.download, info.total, info.expire),
        (1, 2, 3, 4)
    );
    // The stored file holds the decompressed YAML.
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(1)).unwrap(),
        VALID_YAML
    );
    assert_eq!(f.store.get_profile(1).unwrap().unwrap(), created);
    assert_eq!(api.methods(), vec!["config.validate"]);
    assert_eq!(server.user_agents(), vec!["CustomUA/1.0".to_string()]);
    server.finish().await;
}

#[tokio::test]
async fn add_url_profile_prefers_explicit_label_over_content_disposition() {
    let f = fixture();
    let api = MockCoreApi::new();
    let server = scripted_server(vec![ResponseSpec::ok(
        &[("Content-Disposition", CD_FILENAME)],
        VALID_YAML.as_bytes(),
    )])
    .await;
    let url = server.url("/sub");
    let created = profile::add_url_profile(
        &api,
        &f.paths,
        &f.store,
        "  My Subscription  ",
        &url,
        &[],
    )
    .await
    .unwrap();
    assert_eq!(created.label, "My Subscription");
    server.finish().await;
}

#[tokio::test]
async fn add_url_profile_falls_back_to_host_label_without_disposition() {
    let f = fixture();
    let api = MockCoreApi::new();
    let server = scripted_server(vec![ResponseSpec::ok(NO_HEADERS, VALID_YAML.as_bytes())]).await;
    let url = server.url("/sub");
    let created = profile::add_url_profile(&api, &f.paths, &f.store, "", &url, &[])
        .await
        .unwrap();
    assert_eq!(created.label, "127.0.0.1");
    assert_eq!(created.subscription_info, None);
    server.finish().await;
}

#[tokio::test]
async fn add_url_profile_converts_share_links() {
    let f = fixture();
    let api = MockCoreApi::new();
    let server = scripted_server(vec![ResponseSpec::ok(NO_HEADERS, SHARE_LINKS.as_bytes())]).await;
    let url = server.url("/links");
    let created = profile::add_url_profile(&api, &f.paths, &f.store, "Links", &url, &[])
        .await
        .unwrap();
    assert_eq!(created.kind, ProfileType::Url);
    let stored = std::fs::read_to_string(f.paths.profile_file(created.id)).unwrap();
    assert_eq!(proxy_names(&stored), vec!["hk", "us"]);
    assert_eq!(
        api.methods(),
        vec![
            "config.validate",
            "convert.subscription",
            "config.validate"
        ]
    );
    server.finish().await;
}

#[tokio::test]
async fn add_url_profile_rejects_invalid_content_and_stores_nothing() {
    let f = fixture();
    let api = MockCoreApi::new();
    let server = scripted_server(vec![ResponseSpec::ok(NO_HEADERS, INVALID_YAML.as_bytes())]).await;
    let url = server.url("/bad");
    let err = profile::add_url_profile(&api, &f.paths, &f.store, "Bad", &url, &[])
        .await
        .unwrap_err();
    match err {
        CoreError::InvalidConfig(message) => {
            assert_eq!(message, "mock: profile failed validation")
        }
        other => panic!("expected InvalidConfig, got {other:?}"),
    }
    assert!(f.store.list_profiles().unwrap().is_empty());
    assert!(profile_files_in(&f.paths.profiles_dir).is_empty());
    server.finish().await;
}

#[tokio::test]
async fn add_url_profile_propagates_http_failure() {
    let f = fixture();
    let api = MockCoreApi::new();
    let server = scripted_server(vec![ResponseSpec::status(500, "Internal Server Error", b"".to_vec())]).await;
    let url = server.url("/boom");
    let err = profile::add_url_profile(&api, &f.paths, &f.store, "X", &url, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Http(ref message) if message.contains("500")));
    assert!(f.store.list_profiles().unwrap().is_empty());
    assert!(api.calls().is_empty());
    server.finish().await;
}

#[tokio::test]
async fn refresh_url_profile_updates_content_and_info_but_keeps_metadata() {
    let f = fixture();
    let api = MockCoreApi::new();
    let new_body = gzip(VALID_YAML_2.as_bytes());
    let server = scripted_server(vec![
        ResponseSpec::ok(
            &[
                ("Content-Disposition", "attachment; filename=\"Initial.yaml\""),
                ("Subscription-Userinfo", "upload=1; download=2; total=3; expire=4"),
            ],
            gzip(VALID_YAML.as_bytes()),
        ),
        ResponseSpec::ok(
            &[
                ("Content-Disposition", "attachment; filename=\"Renamed.yaml\""),
                ("Subscription-Userinfo", "upload=10; download=20; total=30; expire=40"),
            ],
            new_body,
        ),
        // Failure cases: invalid content, then an HTTP error.
        ResponseSpec::ok(NO_HEADERS, INVALID_YAML.as_bytes()),
        ResponseSpec::status(503, "Service Unavailable", b"".to_vec()),
    ])
    .await;
    let url = server.url("/sub");

    let created = profile::add_url_profile(
        &api,
        &f.paths,
        &f.store,
        "My Label",
        &url,
        &["UA-Add/1.0".to_string()],
    )
    .await
    .unwrap();
    // Distinctive metadata that a refresh must preserve.
    f.store
        .update_profile(created.id, |profile| {
            profile.last_update = 111;
            profile.order = 5;
            profile.selected_map.insert("G".to_string(), "node".to_string());
            profile.unfold_set.push("G".to_string());
            profile.trust_inbounds = true;
            profile.age_secret_key = Some(AGE_SECRET.to_string());
            profile.auto_update = false;
            profile.auto_update_interval_ms = 3_600_000;
        })
        .unwrap();
    let before = f.store.get_profile(created.id).unwrap().unwrap();

    let refreshed = profile::refresh_url_profile(
        &api,
        &f.paths,
        &f.store,
        created.id,
        &["UA-Refresh/2.0".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(refreshed.id, created.id);
    // Label is kept even though the response advertises a new file name.
    assert_eq!(refreshed.label, "My Label");
    assert_eq!(refreshed.kind, ProfileType::Url);
    assert_eq!(refreshed.url, url);
    assert_eq!(refreshed.order, 5);
    assert_eq!(refreshed.selected_map, before.selected_map);
    assert_eq!(refreshed.unfold_set, before.unfold_set);
    assert!(refreshed.trust_inbounds);
    assert_eq!(refreshed.age_secret_key, before.age_secret_key);
    assert!(!refreshed.auto_update);
    assert_eq!(refreshed.auto_update_interval_ms, 3_600_000);
    let info = refreshed.subscription_info.as_ref().unwrap();
    assert_eq!(
        (info.upload, info.download, info.total, info.expire),
        (10, 20, 30, 40)
    );
    assert!(refreshed.last_update > 111);
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(created.id)).unwrap(),
        VALID_YAML_2
    );
    assert_eq!(f.store.get_profile(created.id).unwrap().unwrap(), refreshed);

    // ---- invalid refresh: old file and metadata untouched ----
    let err = profile::refresh_url_profile(&api, &f.paths, &f.store, created.id, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidConfig(ref message) if message == "mock: profile failed validation"));
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(created.id)).unwrap(),
        VALID_YAML_2
    );
    assert_eq!(f.store.get_profile(created.id).unwrap().unwrap(), refreshed);

    // ---- HTTP error: old file and metadata untouched ----
    let err = profile::refresh_url_profile(&api, &f.paths, &f.store, created.id, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Http(ref message) if message.contains("503")));
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(created.id)).unwrap(),
        VALID_YAML_2
    );
    assert_eq!(f.store.get_profile(created.id).unwrap().unwrap(), refreshed);

    // The add used the first UA, the three refreshes used the later UAs/fallback.
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(header_of(&requests[0], "user-agent").as_deref(), Some("UA-Add/1.0"));
    assert_eq!(header_of(&requests[1], "user-agent").as_deref(), Some("UA-Refresh/2.0"));
    assert_eq!(header_of(&requests[2], "user-agent").as_deref(), Some(DEFAULT_USER_AGENT));
    server.finish().await;
}

#[tokio::test]
async fn refresh_url_profile_fills_empty_label_from_response() {
    let f = fixture();
    let api = MockCoreApi::new();
    let server = scripted_server(vec![ResponseSpec::ok(
        &[("Content-Disposition", "attachment; filename=\"Renamed.yaml\"")],
        VALID_YAML.as_bytes(),
    )])
    .await;
    let url = server.url("/sub");
    let mut profile = Profile::new_url("", &url);
    profile.id = 3;
    f.store.upsert_profile(&profile).unwrap();
    std::fs::write(f.paths.profile_file(3), VALID_YAML).unwrap();

    let refreshed = profile::refresh_url_profile(&api, &f.paths, &f.store, 3, &[])
        .await
        .unwrap();
    assert_eq!(refreshed.label, "Renamed.yaml");
    server.finish().await;
}

#[tokio::test]
async fn refresh_url_profile_rejects_non_url_and_missing_profiles() {
    let f = fixture();
    let api = MockCoreApi::new();
    // Missing profile.
    let err = profile::refresh_url_profile(&api, &f.paths, &f.store, 42, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::NotFound(ref id) if id.contains("42")));

    // Custom profile is not refreshable.
    let mut custom = Profile::new_custom("Custom", VALID_YAML);
    custom.id = 1;
    f.store.upsert_profile(&custom).unwrap();
    let err = profile::refresh_url_profile(&api, &f.paths, &f.store, 1, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidConfig(ref message) if message.contains("not a subscription profile")));

    // URL profile with an empty URL.
    let mut empty = Profile::new_url("Empty", "");
    empty.id = 2;
    f.store.upsert_profile(&empty).unwrap();
    let err = profile::refresh_url_profile(&api, &f.paths, &f.store, 2, &[])
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidConfig(_)));
    assert!(api.calls().is_empty());
}

// ---------------------------------------------------------------------------
// Atomic file writes / ConfigBuilder wiring
// ---------------------------------------------------------------------------

#[test]
fn write_config_and_profile_file_are_atomic_and_leave_no_temp_files() {
    let f = fixture();
    let first = ConfigBuilder::build(&AppSettings::default(), VALID_YAML).unwrap();
    profile::write_config(&f.paths, &first).unwrap();
    assert_eq!(
        std::fs::read_to_string(&f.paths.config_path).unwrap(),
        first
    );
    // No temporary files remain next to the config.
    let home = profile_files_in(&f.paths.home_dir);
    assert_eq!(home, vec!["config.yaml"]);

    // Overwriting replaces the content.
    profile::write_config(&f.paths, "mixed-port: 1\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(&f.paths.config_path).unwrap(),
        "mixed-port: 1\n"
    );

    profile::write_profile_file(&f.paths, 9, VALID_YAML).unwrap();
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(9)).unwrap(),
        VALID_YAML
    );
    assert_eq!(profile_files_in(&f.paths.profiles_dir), vec!["9.yaml"]);
    profile::write_profile_file(&f.paths, 9, VALID_YAML_2).unwrap();
    assert_eq!(
        std::fs::read_to_string(f.paths.profile_file(9)).unwrap(),
        VALID_YAML_2
    );
    assert_eq!(profile_files_in(&f.paths.profiles_dir), vec!["9.yaml"]);
}

#[test]
fn build_config_alias_and_profile_issue_conversion() {
    let settings = AppSettings::default();
    let built = ConfigBuilder::build(&settings, VALID_YAML).unwrap();
    assert_eq!(profile::build_config(&settings, VALID_YAML).unwrap(), built);
    let parsed = parse_yaml(&built);
    assert_eq!(
        parsed.get("mixed-port").and_then(serde_yaml::Value::as_u64),
        Some(7890)
    );
    assert_eq!(
        parsed.get("external-controller").and_then(serde_yaml::Value::as_str),
        Some("")
    );
    // The profile's proxies are preserved verbatim.
    assert_eq!(proxy_names(&built), vec!["p1"]);

    // ProfileIssue converts into CoreError::InvalidConfig with the same message.
    let err: CoreError = ProfileIssue("first issue".to_string()).into();
    assert!(matches!(err, CoreError::InvalidConfig(ref message) if message == "first issue"));

    // Invalid YAML is rejected by the builder rather than silently passed on.
    assert!(matches!(
        ConfigBuilder::build(&settings, INVALID_YAML),
        Err(CoreError::Yaml(_))
    ));
}
