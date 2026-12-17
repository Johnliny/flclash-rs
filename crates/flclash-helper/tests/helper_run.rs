//! Integration tests for the real `flclash-rs-helper` binary: CLI behaviour,
//! the HTTP-over-Unix hub, peer authentication and core lifecycle driven
//! through a stub `concord` script.
//!
//! Systemd rendering and command orchestration are covered by the unit tests
//! in `linux.rs`; these tests exercise the built binary end to end without
//! requiring root.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use flclash_helper::client::{HelperClient, HelperClientError};
use flclash_helper::core::sha256_file;
use flclash_helper::protocol::{
    PingResponse, StartRequest, StopRequest, CODE_BAD_REQUEST, CODE_FORBIDDEN, CODE_NOT_FOUND,
    CODE_PROTOCOL_MISMATCH,
};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(10);
const SHORT_WAIT: Duration = Duration::from_secs(5);

/// Stub core: records argv, pid and stdin token in `$FLCLASH_STUB_DIR`, then
/// sleeps until it receives `SIGTERM` (writing `term.txt` in its trap).
const STUB_CORE: &str = r#"#!/bin/sh
dir="${FLCLASH_STUB_DIR:?}"
printf '%s\n' "$@" > "$dir/args.txt"
printf '%s\n' "$$" > "$dir/pid.txt"
cat > "$dir/token.txt"
printf 'stub-core-ready\n' >&2
trap 'printf "term\n" > "$dir/term.txt"; exit 0' TERM INT
while :; do sleep 0.05; done
"#;

fn helper_bin() -> PathBuf {
    match option_env!("CARGO_BIN_EXE_flclash-rs-helper") {
        Some(path) => PathBuf::from(path),
        None => {
            let exe = std::env::current_exe().expect("current test executable");
            let debug_dir = exe
                .parent()
                .and_then(Path::parent)
                .expect("target/debug directory");
            debug_dir.join("flclash-rs-helper")
        }
    }
}

fn current_owner() -> (u32, u32) {
    unsafe { (libc::geteuid(), libc::getegid()) }
}

fn stub_core_path(dir: &Path) -> PathBuf {
    dir.join("stub-core")
}

fn write_stub_core(dir: &Path) -> PathBuf {
    let path = stub_core_path(dir);
    fs::write(&path, STUB_CORE).expect("write stub core");
    let mut permissions = fs::metadata(&path).expect("stat stub core").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).expect("chmod stub core");
    path
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut predicate: F) -> bool {
    let start = Instant::now();
    loop {
        if predicate() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn pid_alive(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            let after_comm = stat
                .rsplit_once(')')
                .map(|(_, rest)| rest.trim_start())
                .unwrap_or("");
            !matches!(after_comm.chars().next(), Some('Z') | Some('X') | None)
        }
        Err(_) => false,
    }
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(helper_bin())
        .args(args)
        .env_remove("FLCLASH_RS_HELPER_SOCKET")
        .env_remove("FLCLASH_RS_CORE_SHA256")
        .env_remove("FLCLASH_HELPER_OWNER_UID")
        .env_remove("FLCLASH_HELPER_OWNER_GID")
        .env_remove("PKEXEC_UID")
        .env_remove("PKEXEC_GID")
        .env_remove("SUDO_UID")
        .env_remove("SUDO_GID")
        .stdin(Stdio::null())
        .output()
        .expect("run flclash-rs-helper")
}

struct RunningHelper {
    child: Child,
    socket: PathBuf,
    log: Arc<Mutex<String>>,
}

impl RunningHelper {
    fn log_text(&self) -> String {
        self.log.lock().expect("helper log mutex").clone()
    }

    fn log_contains(&self, needle: &str) -> bool {
        self.log_text().contains(needle)
    }

    fn wait_log(&self, needle: &str, timeout: Duration) -> bool {
        wait_until(timeout, || self.log_contains(needle))
    }

    fn sigterm(&self) {
        let result = unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        assert_eq!(result, 0, "kill(SIGTERM) helper failed");
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<ExitStatus> {
        wait_for_exit(&mut self.child, timeout)
    }
}

impl Drop for RunningHelper {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        let pid = self.child.id() as i32;
        unsafe { libc::kill(pid, libc::SIGTERM) };
        if wait_for_exit(&mut self.child, Duration::from_secs(8)).is_none() {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}

/// Spawns the helper with `run --socket <socket> <args...>`. The stub-core
/// directory is exported as `FLCLASH_STUB_DIR` so the stub core can find it.
fn spawn_helper_raw(
    temp: &TempDir,
    socket: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> RunningHelper {
    let mut command = Command::new(helper_bin());
    command.arg("run").arg("--socket").arg(socket).args(args);
    command
        .env_remove("FLCLASH_RS_HELPER_SOCKET")
        .env_remove("FLCLASH_RS_CORE_SHA256")
        .env_remove("FLCLASH_HELPER_OWNER_UID")
        .env_remove("FLCLASH_HELPER_OWNER_GID")
        .env("FLCLASH_STUB_DIR", temp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn flclash-rs-helper");
    let stderr = child.stderr.take().expect("helper stderr is piped");
    let log = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&log);
    thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => sink.lock().expect("helper log mutex").push_str(&line),
            }
        }
    });
    RunningHelper {
        child,
        socket: socket.to_path_buf(),
        log,
    }
}

/// Spawns the helper pinned to the stub core and the current user as owner.
fn spawn_helper(temp: &TempDir, socket_name: &str, extra_args: &[&str]) -> RunningHelper {
    let (uid, gid) = current_owner();
    let stub = stub_core_path(temp.path());
    let mut args: Vec<String> = vec![
        "--owner-uid".to_string(),
        uid.to_string(),
        "--owner-gid".to_string(),
        gid.to_string(),
        "--core".to_string(),
        stub.display().to_string(),
    ];
    args.extend(extra_args.iter().map(|value| value.to_string()));
    let socket = temp.path().join(socket_name);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    spawn_helper_raw(temp, &socket, &refs, &[])
}

fn wait_for_ping(socket: &Path, timeout: Duration) -> PingResponse {
    let client = HelperClient::new(socket);
    let deadline = Instant::now() + timeout;
    loop {
        match client.ping(Duration::from_millis(500)) {
            Ok(ping) => return ping,
            Err(error) => {
                if Instant::now() >= deadline {
                    panic!(
                        "helper did not answer ping on {}: {error}",
                        socket.display()
                    );
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

struct RawResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl RawResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|error| panic!("response body is not JSON ({error}): {:?}", self.body))
    }

    fn assert_error(&self, status: u16, code: &str) {
        assert_eq!(self.status, status, "body: {}", self.body);
        let json = self.json();
        assert_eq!(json["code"], code, "body: {}", self.body);
        let message = json["error"].as_str().unwrap_or("");
        assert!(!message.is_empty(), "empty error message: {}", self.body);
    }

    fn error_message(&self) -> String {
        self.json()["error"].as_str().unwrap_or("").to_string()
    }
}

fn parse_raw_response(raw: &str) -> RawResponse {
    let (head, body) = raw
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("response has no header terminator: {raw:?}"));
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let mut parts = status_line.split_whitespace();
    assert_eq!(parts.next(), Some("HTTP/1.1"), "status line: {status_line}");
    let status: u16 = parts
        .next()
        .unwrap_or_else(|| panic!("missing status code in {status_line:?}"))
        .parse()
        .unwrap_or_else(|_| panic!("bad status code in {status_line:?}"));
    let headers = lines
        .filter_map(|line| {
            line.split_once(": ").map(|(key, value)| {
                (key.to_ascii_lowercase(), value.to_string())
            })
        })
        .collect();
    RawResponse {
        status,
        headers,
        body: body.to_string(),
    }
}

fn raw_request(socket: &Path, request: &str) -> RawResponse {
    let mut stream = UnixStream::connect(socket)
        .unwrap_or_else(|error| panic!("connect {}: {error}", socket.display()));
    stream
        .set_read_timeout(Some(SHORT_WAIT))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(SHORT_WAIT))
        .expect("set write timeout");
    stream
        .write_all(request.as_bytes())
        .expect("write raw request");
    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).expect("read raw response");
    let text = String::from_utf8(buffer).expect("response is UTF-8");
    parse_raw_response(&text)
}

fn get_raw(socket: &Path, target: &str) -> RawResponse {
    raw_request(
        socket,
        &format!(
            "GET {target} HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nConnection: close\r\n\r\n"
        ),
    )
}

fn post_raw(socket: &Path, target: &str, body: &str) -> RawResponse {
    raw_request(
        socket,
        &format!(
            "POST {target} HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    )
}

fn valid_address(uid: u32, tag: &str) -> String {
    format!(
        "/run/user/{uid}/flclash-rs-core-helper-it-{tag}-{}.sock",
        std::process::id()
    )
}

fn is_hex32(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn assert_rejected(error: HelperClientError, expected_code: &str, expected_message_part: &str) {
    match error {
        HelperClientError::Rejected { code, message } => {
            assert_eq!(code, expected_code, "message: {message}");
            assert!(
                message.contains(expected_message_part),
                "message {message:?} does not contain {expected_message_part:?}"
            );
        }
        other => panic!("expected a rejected request, got {other:?}"),
    }
}

/// Waits until the stub core has consumed its stdin token (which it does after
/// recording argv and pid) and returns the stub's pid.
fn wait_for_core_start(dir: &Path, expected_token: &str) -> u32 {
    let pid_path = dir.join("pid.txt");
    let token_path = dir.join("token.txt");
    let expected_token_file = format!("{expected_token}\n");
    assert!(
        wait_until(WAIT, || {
            fs::read_to_string(&token_path)
                .map(|value| value == expected_token_file)
                .unwrap_or(false)
        }),
        "stub core never received the expected token; log dir: {}",
        dir.display()
    );
    let pid_text = fs::read_to_string(&pid_path).expect("read stub pid");
    let pid: u32 = pid_text.trim().parse().expect("stub pid is a number");
    assert!(pid > 0, "stub pid must be positive");
    pid
}

#[test]
fn cli_version_help_and_usage_errors() {
    let version = run_cli(&["--version"]);
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8_lossy(&version.stdout),
        format!("flclash-rs-helper {}\n", env!("CARGO_PKG_VERSION"))
    );

    let version_command = run_cli(&["version"]);
    assert!(version_command.status.success());
    assert_eq!(
        String::from_utf8_lossy(&version_command.stdout),
        format!("flclash-rs-helper {}\n", env!("CARGO_PKG_VERSION"))
    );

    let help = run_cli(&["help"]);
    assert!(help.status.success());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("USAGE:"), "{help_stdout}");
    assert!(
        help_stdout.contains("flclash-rs-helper [run] [OPTIONS]"),
        "{help_stdout}"
    );
    assert!(help_stdout.contains("INSTALL OPTIONS:"), "{help_stdout}");

    let run_help = run_cli(&["run", "--help"]);
    assert!(run_help.status.success());
    assert!(
        String::from_utf8_lossy(&run_help.stdout).contains("RUN OPTIONS:"),
        "run --help should print the usage"
    );

    let unknown_command = run_cli(&["bogus"]);
    assert_eq!(unknown_command.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&unknown_command.stderr);
    assert!(stderr.contains("unknown command 'bogus'"), "{stderr}");
    assert!(
        stderr.contains("Run 'flclash-rs-helper help' for usage."),
        "{stderr}"
    );

    let unknown_option = run_cli(&["run", "--bogus"]);
    assert_eq!(unknown_option.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&unknown_option.stderr);
    assert!(stderr.contains("unknown option '--bogus'"), "{stderr}");

    let bad_uid = run_cli(&["run", "--owner-uid", "nope"]);
    assert_eq!(bad_uid.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&bad_uid.stderr);
    assert!(
        stderr.contains("--owner-uid: expected a non-negative integer, got 'nope'"),
        "{stderr}"
    );

    let missing_value = run_cli(&["run", "--socket"]);
    assert_eq!(missing_value.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&missing_value.stderr);
    assert!(stderr.contains("--socket requires a value"), "{stderr}");
}

#[test]
fn install_requires_root_and_uninstall_with_custom_unit_dir_is_idempotent() {
    let temp = TempDir::new().expect("tempdir");
    let euid = unsafe { libc::geteuid() };

    // `install` must refuse to touch the system as a normal user.
    let unit_dir = temp.path().join("units");
    let unit_dir_text = unit_dir.display().to_string();
    let install = run_cli(&[
        "install",
        "--owner-uid",
        "1000",
        "--owner-gid",
        "1000",
        "--unit-dir",
        &unit_dir_text,
        "--no-systemctl",
    ]);
    if euid != 0 {
        assert_eq!(
            install.status.code(),
            Some(1),
            "stderr: {}",
            String::from_utf8_lossy(&install.stderr)
        );
        let stderr = String::from_utf8_lossy(&install.stderr);
        assert!(
            stderr.contains(
                "[flclash-rs-helper] error: install requires root; run through pkexec/sudo"
            ),
            "{stderr}"
        );
        assert!(!unit_dir.join("flclash-rs-helper.service").exists());
    } else {
        // Running as root is unusual for the test suite; a private unit dir
        // still lets the real install path run without touching /etc.
        assert!(
            install.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&install.stderr)
        );
        assert!(unit_dir.join("flclash-rs-helper.service").is_file());
    }

    // `uninstall --unit-dir` is the supported non-root test mode.
    let unit_path = unit_dir.join("flclash-rs-helper.service");
    fs::create_dir_all(&unit_dir).expect("create unit dir");
    fs::write(&unit_path, "[Unit]\nDescription=test helper\n").expect("write unit file");
    let uninstall = run_cli(&[
        "uninstall",
        "--unit-dir",
        &unit_dir_text,
        "--no-systemctl",
    ]);
    assert!(
        uninstall.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&uninstall.stderr)
    );
    let stdout = String::from_utf8_lossy(&uninstall.stdout);
    assert!(
        stdout.contains(&format!(
            "[flclash-rs-helper] uninstalled {}",
            unit_path.display()
        )),
        "{stdout}"
    );
    assert!(!unit_path.exists());
    assert!(
        String::from_utf8_lossy(&uninstall.stderr).is_empty(),
        "no systemctl warnings expected with --no-systemctl"
    );

    let again = run_cli(&[
        "uninstall",
        "--unit-dir",
        &unit_dir_text,
        "--no-systemctl",
    ]);
    assert!(again.status.success());
    let stdout = String::from_utf8_lossy(&again.stdout);
    assert!(stdout.contains("(no unit was installed)"), "{stdout}");
    assert!(!unit_path.exists());

    if euid != 0 {
        let denied = run_cli(&["uninstall", "--no-systemctl"]);
        assert_eq!(denied.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&denied.stderr);
        assert!(
            stderr.contains(
                "uninstall requires root; run through pkexec/sudo (or pass --unit-dir for a test install)"
            ),
            "{stderr}"
        );
    }
}

#[test]
fn run_refuses_bad_cores_and_pinned_sha_mismatch() {
    let temp = TempDir::new().expect("tempdir");
    let (uid, gid) = current_owner();
    let uid_text = uid.to_string();
    let gid_text = gid.to_string();
    let stub = write_stub_core(temp.path());
    let stub_text = stub.display().to_string();
    let actual_sha = sha256_file(&stub).expect("hash stub core");

    // Missing explicit --core.
    let missing_socket = temp.path().join("missing.sock");
    let missing_socket_text = missing_socket.display().to_string();
    let missing_core = temp.path().join("no-such-core");
    let missing_core_text = missing_core.display().to_string();
    let missing = run_cli(&[
        "run",
        "--socket",
        &missing_socket_text,
        "--owner-uid",
        &uid_text,
        "--owner-gid",
        &gid_text,
        "--core",
        &missing_core_text,
    ]);
    assert_eq!(
        missing.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("core binary not found"), "{stderr}");
    assert!(!missing_socket.exists());

    // Malformed --expected-sha.
    let bad_sha_socket = temp.path().join("bad-sha.sock");
    let bad_sha_socket_text = bad_sha_socket.display().to_string();
    let bad_sha = run_cli(&[
        "run",
        "--socket",
        &bad_sha_socket_text,
        "--owner-uid",
        &uid_text,
        "--owner-gid",
        &gid_text,
        "--core",
        &stub_text,
        "--expected-sha",
        "xyz",
    ]);
    assert_eq!(
        bad_sha.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&bad_sha.stderr)
    );
    let stderr = String::from_utf8_lossy(&bad_sha.stderr);
    assert!(
        stderr.contains("expected core SHA-256 must be 64 lowercase hex characters, got 'xyz'"),
        "{stderr}"
    );
    assert!(!bad_sha_socket.exists());

    // Pinned SHA that does not match the core binary.
    let mismatch_socket = temp.path().join("mismatch.sock");
    let mismatch_socket_text = mismatch_socket.display().to_string();
    let wrong_sha = "0".repeat(64);
    let mismatch = run_cli(&[
        "run",
        "--socket",
        &mismatch_socket_text,
        "--owner-uid",
        &uid_text,
        "--owner-gid",
        &gid_text,
        "--core",
        &stub_text,
        "--expected-sha",
        &wrong_sha,
    ]);
    assert_eq!(
        mismatch.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&mismatch.stderr)
    );
    let stderr = String::from_utf8_lossy(&mismatch.stderr);
    assert!(
        stderr.contains(&format!(
            "core SHA-256 mismatch: expected {wrong_sha}, got {actual_sha}"
        )),
        "{stderr}"
    );
    assert!(stderr.contains("refusing to start"), "{stderr}");
    assert!(!mismatch_socket.exists());

    // Matching pin starts normally.
    let pinned_socket = temp.path().join("pinned.sock");
    let mut pinned = spawn_helper_raw(
        &temp,
        &pinned_socket,
        &[
            "--owner-uid",
            &uid_text,
            "--owner-gid",
            &gid_text,
            "--core",
            &stub_text,
            "--expected-sha",
            &actual_sha,
        ],
        &[],
    );
    let ping = wait_for_ping(&pinned.socket, WAIT);
    assert_eq!(ping.core_sha256, actual_sha);
    assert!(
        !pinned.log_contains("no pinned core SHA-256"),
        "a matching pin must not trigger the unpinned warning"
    );
    pinned.sigterm();
    let status = pinned.wait_exit(WAIT).expect("pinned helper exits");
    assert_eq!(status.code(), Some(0));
    assert!(!pinned_socket.exists());
}

#[test]
fn run_serves_ping_and_validates_requests() {
    let temp = TempDir::new().expect("tempdir");
    let (uid, gid) = current_owner();
    let stub = write_stub_core(temp.path());
    let mut helper = spawn_helper(&temp, "http.sock", &[]);
    let ping = wait_for_ping(&helper.socket, WAIT);

    let actual_sha = sha256_file(&stub).expect("hash stub core");
    let canonical_stub = fs::canonicalize(&stub).expect("canonical stub core");
    assert_eq!(ping.protocol, 1);
    assert_eq!(ping.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(ping.core_sha256, actual_sha);
    assert_eq!(ping.core_path, canonical_stub.display().to_string());

    // The socket is reachable by the owner only via mode 0666 + peer auth.
    let mode = fs::metadata(&helper.socket)
        .expect("stat helper socket")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o666, "helper socket mode");

    // Raw HTTP/1.1 shape: JSON content type, protocol header, length, close.
    let response = get_raw(&helper.socket, "/ping");
    assert_eq!(response.status, 200, "body: {}", response.body);
    assert_eq!(response.header("content-type"), Some("application/json"));
    assert_eq!(response.header("x-flclash-helper-protocol"), Some("1"));
    assert_eq!(response.header("connection"), Some("close"));
    let content_length = response.body.len().to_string();
    assert_eq!(response.header("content-length"), Some(content_length.as_str()));
    let json = response.json();
    assert_eq!(json["protocol"], 1);
    assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(json["core_sha256"], actual_sha);
    assert_eq!(json["core_path"], canonical_stub.display().to_string());

    // Allowed Host spellings (with optional ports) are accepted.
    for host in [
        "localhost",
        "127.0.0.1",
        "127.0.0.1:7890",
        "localhost:7890",
        "flclash-rs-helper",
        "[::1]",
        "[::1]:7890",
    ] {
        let request = format!(
            "GET /ping HTTP/1.1\r\nHost: {host}\r\nx-flclash-helper-protocol: 1\r\nConnection: close\r\n\r\n"
        );
        let response = raw_request(&helper.socket, &request);
        assert_eq!(response.status, 200, "Host: {host} body: {}", response.body);
    }

    // Missing protocol header.
    let response = raw_request(
        &helper.socket,
        "GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    response.assert_error(400, CODE_PROTOCOL_MISMATCH);
    assert!(response
        .error_message()
        .contains("missing x-flclash-helper-protocol header"));

    // Unsupported protocol version.
    let response = raw_request(
        &helper.socket,
        "GET /ping HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 2\r\nConnection: close\r\n\r\n",
    );
    response.assert_error(400, CODE_PROTOCOL_MISMATCH);
    assert!(response
        .error_message()
        .contains("unsupported helper protocol version: 2"));

    // Missing Host header.
    let response = raw_request(
        &helper.socket,
        "GET /ping HTTP/1.1\r\nx-flclash-helper-protocol: 1\r\nConnection: close\r\n\r\n",
    );
    response.assert_error(400, CODE_BAD_REQUEST);
    assert!(response.error_message().contains("missing Host header"));

    // Host outside the allow-list.
    let response = raw_request(
        &helper.socket,
        "GET /ping HTTP/1.1\r\nHost: evil.example\r\nx-flclash-helper-protocol: 1\r\nConnection: close\r\n\r\n",
    );
    response.assert_error(400, CODE_BAD_REQUEST);
    assert!(response
        .error_message()
        .contains("Host header must be localhost, 127.0.0.1, flclash-rs-helper or [::1]"));

    // POST bodies require a JSON Content-Type.
    let body = r#"{"session_id":"0123456789abcdef0123456789abcdef"}"#;
    let response = raw_request(
        &helper.socket,
        &format!(
            "POST /stop HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    response.assert_error(400, CODE_BAD_REQUEST);
    assert!(response
        .error_message()
        .contains("POST bodies require Content-Type: application/json"));

    let response = raw_request(
        &helper.socket,
        &format!(
            "POST /stop HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    response.assert_error(400, CODE_BAD_REQUEST);
    assert!(response
        .error_message()
        .contains("Content-Type must be application/json (got text/plain)"));

    // Malformed JSON body.
    let response = post_raw(&helper.socket, "/stop", "{");
    response.assert_error(400, CODE_BAD_REQUEST);
    assert!(response.error_message().contains("invalid JSON body"));

    // Unknown routes.
    let response = get_raw(&helper.socket, "/nope");
    response.assert_error(404, CODE_NOT_FOUND);
    assert!(response
        .error_message()
        .contains("route GET /nope not found"));
    let response = post_raw(&helper.socket, "/nope", "{}");
    response.assert_error(404, CODE_NOT_FOUND);
    assert!(response
        .error_message()
        .contains("route POST /nope not found"));

    // Error responses are logged; successful requests are not.
    let socket_text = helper.socket.display().to_string();
    assert!(
        helper.wait_log(
            "request GET /nope -> 404 (not_found): route GET /nope not found",
            SHORT_WAIT
        ),
        "log: {}",
        helper.log_text()
    );
    assert!(
        helper.wait_log(&format!("listening on {socket_text}"), SHORT_WAIT),
        "log: {}",
        helper.log_text()
    );
    assert!(
        helper.wait_log(&format!("as owner {uid}:{gid}"), SHORT_WAIT),
        "log: {}",
        helper.log_text()
    );
    if unsafe { libc::geteuid() } != 0 {
        assert!(
            helper.wait_log("warning: running without root", WAIT),
            "log: {}",
            helper.log_text()
        );
    }

    helper.sigterm();
    let status = helper.wait_exit(WAIT).expect("helper exits after SIGTERM");
    assert_eq!(status.code(), Some(0));
    assert!(!helper.socket.exists());
    assert!(
        helper.wait_log(
            "shutting down: stopped 0 core session(s), removed socket=true",
            SHORT_WAIT
        ),
        "log: {}",
        helper.log_text()
    );
}

#[test]
fn start_and_stop_manage_stub_core_sessions() {
    let temp = TempDir::new().expect("tempdir");
    let (uid, _gid) = current_owner();
    let stub = write_stub_core(temp.path());
    let actual_sha = sha256_file(&stub).expect("hash stub core");
    let mut helper = spawn_helper(&temp, "lifecycle.sock", &[]);
    let ping = wait_for_ping(&helper.socket, WAIT);
    assert_eq!(ping.core_sha256, actual_sha);

    let client = HelperClient::new(&helper.socket);
    let address_one = valid_address(uid, "one");
    let token_one = "a1".repeat(16);
    let first = client
        .start(
            &StartRequest {
                address: address_one.clone(),
                token: token_one.clone(),
            },
            SHORT_WAIT,
        )
        .expect("start first core");
    assert!(is_hex32(&first.session_id), "session id: {}", first.session_id);
    assert!(first.pid > 0);
    assert_eq!(first.core_sha256, actual_sha);

    let first_pid = wait_for_core_start(temp.path(), &token_one);
    assert_eq!(first_pid, first.pid, "stub pid must match the reported pid");
    assert!(pid_alive(first_pid));
    let args = fs::read_to_string(temp.path().join("args.txt")).expect("read stub args");
    assert_eq!(
        args, format!("{address_one}\n"),
        "core must receive the address as its single positional argument"
    );
    let token = fs::read_to_string(temp.path().join("token.txt")).expect("read stub token");
    assert_eq!(token, format!("{token_one}\n"));
    assert!(
        helper.wait_log(
            &format!(
                "started core session={} pid={} address={}",
                first.session_id, first.pid, address_one
            ),
            WAIT
        ),
        "log: {}",
        helper.log_text()
    );
    assert!(
        helper.wait_log("[concord] stub-core-ready", WAIT),
        "core stderr must be forwarded; log: {}",
        helper.log_text()
    );

    // A second core can run alongside the first.
    let address_two = valid_address(uid, "two");
    let token_two = "b2".repeat(16);
    let second = client
        .start(
            &StartRequest {
                address: address_two.clone(),
                token: token_two.clone(),
            },
            SHORT_WAIT,
        )
        .expect("start second core");
    assert!(is_hex32(&second.session_id));
    assert_ne!(second.session_id, first.session_id);
    let second_pid = wait_for_core_start(temp.path(), &token_two);
    assert_eq!(second_pid, second.pid);
    assert_ne!(second_pid, first_pid);
    assert!(pid_alive(first_pid) && pid_alive(second_pid));
    let args = fs::read_to_string(temp.path().join("args.txt")).expect("read stub args");
    assert_eq!(args, format!("{address_two}\n"));

    // Stopping the first session terminates only that core.
    let stopped = client
        .stop(
            &StopRequest {
                session_id: first.session_id.clone(),
            },
            SHORT_WAIT,
        )
        .expect("stop first core");
    assert_eq!(stopped.session_id, first.session_id);
    assert!(stopped.stopped);
    assert!(
        wait_until(SHORT_WAIT, || !pid_alive(first_pid)),
        "first core should be gone from /proc after stop"
    );
    assert!(pid_alive(second_pid), "second core must survive");
    assert!(
        wait_until(SHORT_WAIT, || temp.path().join("term.txt").is_file()),
        "stub core should have run its SIGTERM trap"
    );
    assert!(
        helper.wait_log(
            &format!(
                "stopped core session={} pid={} (terminated=true)",
                first.session_id, first_pid
            ),
            SHORT_WAIT
        ),
        "log: {}",
        helper.log_text()
    );
    assert!(pid_alive(second_pid), "second core must still be alive");

    // Stopping again is a harmless no-op.
    let again = client
        .stop(
            &StopRequest {
                session_id: first.session_id.clone(),
            },
            SHORT_WAIT,
        )
        .expect("stop first core again");
    assert!(!again.stopped);

    // Unknown but well-formed session ids report `stopped: false`.
    let unknown = client
        .stop(
            &StopRequest {
                session_id: "0123456789abcdef0123456789abcdef".to_string(),
            },
            SHORT_WAIT,
        )
        .expect("stop unknown session");
    assert!(!unknown.stopped);

    // Invalid session ids are rejected as bad requests.
    let error = client
        .stop(
            &StopRequest {
                session_id: "nope".to_string(),
            },
            SHORT_WAIT,
        )
        .expect_err("short session id must be rejected");
    assert_rejected(
        error,
        CODE_BAD_REQUEST,
        "session id must be 32 lowercase hex digits",
    );

    // Invalid start arguments are rejected as bad requests.
    let error = client
        .start(
            &StartRequest {
                address: "/tmp/outside.sock".to_string(),
                token: "a1".repeat(16),
            },
            SHORT_WAIT,
        )
        .expect_err("address outside the runtime dir must be rejected");
    assert_rejected(error, CODE_BAD_REQUEST, "address must live under /run/user/");
    let error = client
        .start(
            &StartRequest {
                address: valid_address(uid, "bad-token"),
                token: "zz".to_string(),
            },
            SHORT_WAIT,
        )
        .expect_err("malformed token must be rejected");
    assert_rejected(error, CODE_BAD_REQUEST, "token must be 32 lowercase hex digits");

    // Stop the second core, then verify a running core is cleaned up when the
    // helper itself receives SIGTERM.
    let stopped = client
        .stop(
            &StopRequest {
                session_id: second.session_id.clone(),
            },
            SHORT_WAIT,
        )
        .expect("stop second core");
    assert!(stopped.stopped);
    assert!(wait_until(SHORT_WAIT, || !pid_alive(second_pid)));

    let token_three = "c3".repeat(16);
    let third = client
        .start(
            &StartRequest {
                address: valid_address(uid, "three"),
                token: token_three.clone(),
            },
            SHORT_WAIT,
        )
        .expect("start third core");
    let third_pid = wait_for_core_start(temp.path(), &token_three);
    assert_eq!(third_pid, third.pid);
    assert!(pid_alive(third_pid));

    helper.sigterm();
    let status = helper.wait_exit(WAIT).expect("helper exits after SIGTERM");
    assert_eq!(status.code(), Some(0));
    assert!(
        wait_until(SHORT_WAIT, || !pid_alive(third_pid)),
        "running core must be stopped on helper SIGTERM"
    );
    assert!(!helper.socket.exists(), "helper socket must be removed");
    assert!(
        helper.wait_log(
            "shutting down: stopped 1 core session(s), removed socket=true",
            SHORT_WAIT
        ),
        "log: {}",
        helper.log_text()
    );
}

#[test]
fn peer_that_is_not_the_owner_is_forbidden() {
    let temp = TempDir::new().expect("tempdir");
    let euid = unsafe { libc::geteuid() };
    let other = if euid == 65534 { 65533 } else { 65534 };
    let stub = write_stub_core(temp.path());
    let socket = temp.path().join("owner-only.sock");
    let other_text = other.to_string();
    let stub_text = stub.display().to_string();

    let mut helper = spawn_helper_raw(
        &temp,
        &socket,
        &[
            "--owner-uid",
            &other_text,
            "--owner-gid",
            &other_text,
            "--core",
            &stub_text,
        ],
        &[],
    );
    assert!(
        wait_until(WAIT, || socket.exists()),
        "helper never created {}",
        socket.display()
    );

    // The socket file can appear before the accept loop is ready; retry
    // transient connect failures, but a successful ping is a test failure.
    let client = HelperClient::new(&socket);
    let deadline = Instant::now() + WAIT;
    let (code, message) = loop {
        match client.ping(Duration::from_millis(500)) {
            Err(HelperClientError::Rejected { code, message }) => break (code, message),
            Err(HelperClientError::Unavailable(_)) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            other => panic!("expected a forbidden rejection, got {other:?}"),
        }
    };
    assert_eq!(code, CODE_FORBIDDEN);
    assert!(
        message.contains(&format!("peer uid {euid} is not the helper owner")),
        "{message}"
    );
    assert!(
        message.contains(&format!("(uid {other})")),
        "{message}"
    );

    // Raw requests are rejected before protocol/host/body validation.
    let response = raw_request(
        &socket,
        "GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    );
    response.assert_error(403, CODE_FORBIDDEN);
    assert!(response.error_message().contains("not the helper owner"));

    let start_body = serde_json::json!({
        "address": valid_address(other, "forbidden"),
        "token": "a1".repeat(16),
    })
    .to_string();
    let response = post_raw(&socket, "/start", &start_body);
    response.assert_error(403, CODE_FORBIDDEN);
    assert!(response.error_message().contains("not the helper owner"));
    assert!(
        helper.wait_log(
            &format!("request POST /start -> 403 (forbidden): peer uid {euid} is not the helper owner (uid {other})"),
            SHORT_WAIT
        ),
        "log: {}",
        helper.log_text()
    );

    helper.sigterm();
    let status = helper.wait_exit(WAIT).expect("helper exits after SIGTERM");
    assert_eq!(status.code(), Some(0));
    assert!(!socket.exists());
}

#[test]
fn second_helper_is_refused_and_socket_paths_are_handled_safely() {
    let temp = TempDir::new().expect("tempdir");
    let (uid, gid) = current_owner();
    let stub = write_stub_core(temp.path());
    let uid_text = uid.to_string();
    let gid_text = gid.to_string();
    let stub_text = stub.display().to_string();

    // A live helper on the same socket refuses a second instance.
    let live_socket = temp.path().join("live.sock");
    let mut first = spawn_helper_raw(
        &temp,
        &live_socket,
        &[
            "--owner-uid",
            &uid_text,
            "--owner-gid",
            &gid_text,
            "--core",
            &stub_text,
        ],
        &[],
    );
    let _ = wait_for_ping(&first.socket, WAIT);

    let live_socket_text = live_socket.display().to_string();
    let second = run_cli(&[
        "run",
        "--socket",
        &live_socket_text,
        "--owner-uid",
        &uid_text,
        "--owner-gid",
        &gid_text,
        "--core",
        &stub_text,
    ]);
    assert_eq!(
        second.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains(&format!(
            "another helper is already listening on {}",
            live_socket.display()
        )),
        "{stderr}"
    );
    assert_eq!(
        HelperClient::new(&live_socket)
            .ping(SHORT_WAIT)
            .expect("first helper still answers")
            .protocol,
        1
    );
    first.sigterm();
    let status = first.wait_exit(WAIT).expect("first helper exits");
    assert_eq!(status.code(), Some(0));
    assert!(!live_socket.exists());

    // A regular file at the socket path is never removed.
    let plain = temp.path().join("plain.sock");
    fs::write(&plain, "do not delete me").expect("write plain file");
    let plain_text = plain.display().to_string();
    let refused = run_cli(&[
        "run",
        "--socket",
        &plain_text,
        "--owner-uid",
        &uid_text,
        "--owner-gid",
        &gid_text,
        "--core",
        &stub_text,
    ]);
    assert_eq!(
        refused.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains(&format!(
            "refusing to remove non-socket file at {}",
            plain.display()
        )),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(&plain).expect("plain file intact"),
        "do not delete me"
    );

    // A stale socket left behind by a crashed helper is replaced.
    let stale = temp.path().join("stale.sock");
    let listener = UnixListener::bind(&stale).expect("bind stale socket");
    drop(listener);
    assert!(
        stale.exists(),
        "dropping a UnixListener leaves the socket file behind"
    );
    let mut restarted = spawn_helper_raw(
        &temp,
        &stale,
        &[
            "--owner-uid",
            &uid_text,
            "--owner-gid",
            &gid_text,
            "--core",
            &stub_text,
        ],
        &[],
    );
    let ping = wait_for_ping(&restarted.socket, WAIT);
    assert_eq!(ping.protocol, 1);
    restarted.sigterm();
    let status = restarted.wait_exit(WAIT).expect("restarted helper exits");
    assert_eq!(status.code(), Some(0));
    assert!(!stale.exists());

    // A missing parent directory is created for the socket.
    let nested = temp
        .path()
        .join("nested")
        .join("runtime")
        .join("helper.sock");
    let mut nested_helper = spawn_helper_raw(
        &temp,
        &nested,
        &[
            "--owner-uid",
            &uid_text,
            "--owner-gid",
            &gid_text,
            "--core",
            &stub_text,
        ],
        &[],
    );
    let _ = wait_for_ping(&nested_helper.socket, WAIT);
    assert!(
        nested.parent().expect("nested socket parent").is_dir(),
        "helper should create the socket parent directory"
    );
    nested_helper.sigterm();
    let status = nested_helper.wait_exit(WAIT).expect("nested helper exits");
    assert_eq!(status.code(), Some(0));
    assert!(!nested.exists());
}

#[test]
fn run_without_owner_flags_defaults_to_current_user() {
    let temp = TempDir::new().expect("tempdir");
    let euid = unsafe { libc::geteuid() };
    let egid = unsafe { libc::getegid() };
    let stub = write_stub_core(temp.path());
    let socket = temp.path().join("default-owner.sock");
    let socket_text = socket.display().to_string();
    let stub_text = stub.display().to_string();

    if euid == 0 {
        // A root invocation must name the owner instead of silently running
        // cores as root.
        let output = run_cli(&["run", "--socket", &socket_text, "--core", &stub_text]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("owner uid is required when running as root"),
            "{stderr}"
        );
        return;
    }

    let mut helper = spawn_helper_raw(&temp, &socket, &["--core", &stub_text], &[]);
    let _ = wait_for_ping(&helper.socket, WAIT);
    assert!(
        helper.wait_log(&format!("as owner {euid}:{egid}"), WAIT),
        "log: {}",
        helper.log_text()
    );
    assert!(
        helper.wait_log("warning: running without root", WAIT),
        "log: {}",
        helper.log_text()
    );
    helper.sigterm();
    let status = helper.wait_exit(WAIT).expect("helper exits after SIGTERM");
    assert_eq!(status.code(), Some(0));
    assert!(!socket.exists());
}
