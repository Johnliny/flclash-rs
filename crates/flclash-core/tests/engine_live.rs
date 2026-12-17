//! Live acceptance tests for the engine against the real Concord core.
//!
//! Run with:
//!   cargo test -p flclash-core --test engine_live -- --nocapture --test-threads=1
//!
//! The tests skip gracefully (a printed `SKIP:` line, exit code 0) when the
//! Concord binary, the real profile or the geo databases are unavailable.
//! Point `FLCLASH_RS_CORE` at a core binary to override the discovered one.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use flclash_core::engine::Engine;
use flclash_core::model::*;
use flclash_core::paths::Paths;
use flclash_core::store::Store;

// ---------------------------------------------------------------------------
// Test harness helpers
// ---------------------------------------------------------------------------

fn resolve_bin() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("FLCLASH_RS_CORE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let candidates = [
        root.join("FlClash/concord/target/debug/concord"),
        root.join("FlClash/concord/target/release/concord"),
        PathBuf::from("/home/chanlim/deepseek-harness/FlClash/concord/target/debug/concord"),
    ];
    candidates.into_iter().find(|candidate| candidate.is_file())
}

fn real_profile_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("FLCLASH_RS_TEST_PROFILE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let path = PathBuf::from(home).join(
        ".local/share/com.follow.clash/profiles/391641275637436416.yaml",
    );
    path.is_file().then_some(path)
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

/// Minimal RFC 1321 MD5 (hex) so the test can map FlClash's provider cache
/// (`md5(name@url)`) onto the profile's `ruleset/<name>.yaml` paths without
/// pulling in a new dependency.
fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9,
        14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15,
        21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a
                .wrapping_add(f)
                .wrapping_add(K[i])
                .wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

/// Extract `key`'s value from a single-line inline-YAML mapping entry
/// (`url: 'https://...'`, `path: ./ruleset/name.yaml`).
fn inline_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pos = line.find(key)?;
    let rest = line[pos + key.len()..].trim_start();
    let first = rest.as_bytes().first().copied()?;
    if first == b'\'' || first == b'"' {
        let quote = first as char;
        let end = rest[1..].find(quote)?;
        Some(&rest[1..1 + end])
    } else {
        let end = rest
            .find(|c: char| c == ',' || c == '}' || c.is_whitespace())
            .unwrap_or(rest.len());
        Some(&rest[..end])
    }
}

/// Copy cached rule-provider payloads from FlClash's data dir into
/// `<home>/ruleset/<file>` so the core can load them offline (exactly what the
/// importer does for real profiles).
fn seed_rule_providers(paths: &Paths, yaml: &str) {
    let Some(data_dir) = paths.flclash_data_dir.clone() else {
        return;
    };
    let cache = data_dir.join("profiles/providers/391641275637436416/rules");
    if !cache.is_dir() {
        eprintln!("[live] no FlClash rule-provider cache at {}", cache.display());
        return;
    }
    let ruleset = paths.home_dir.join("ruleset");
    if std::fs::create_dir_all(&ruleset).is_err() {
        return;
    }
    let mut seeded = 0usize;
    for line in yaml.lines() {
        let line = line.trim();
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        if !rest.trim_start().starts_with('{') {
            continue;
        }
        let name = name.trim();
        let (Some(url), Some(path)) = (inline_field(rest, "url:"), inline_field(rest, "path:"))
        else {
            continue;
        };
        let filename = path.rsplit('/').next().unwrap_or(path);
        let digest = md5_hex(format!("{name}@{url}").as_bytes());
        let src = cache.join(&digest);
        if src.is_file() && std::fs::copy(&src, ruleset.join(filename)).is_ok() {
            seeded += 1;
        }
    }
    eprintln!(
        "[live] seeded {seeded} cached rule providers into {}",
        ruleset.display()
    );
}

fn snapshot_summary(snapshot: &EngineSnapshot) -> String {
    format!(
        "connected={} core_running={} engine={:?} faults={:?} general={:?} groups={} nodes={} warnings={:?} notices={:?} logs={}",
        snapshot.connected,
        snapshot.core_running,
        snapshot.engine,
        snapshot.engine.faults,
        snapshot.general.as_ref().map(|g| (&g.mixed_port, &g.mode)),
        snapshot.proxy_groups.groups.len(),
        snapshot.proxy_groups.nodes.len(),
        snapshot.warnings,
        snapshot
            .notices
            .iter()
            .rev()
            .take(5)
            .map(|n| format!("[{}] {:?}: {}", n.seq, n.level, n.text))
            .collect::<Vec<_>>(),
        snapshot.logs.len(),
    )
}

fn wait_until<F>(timeout: Duration, label: &str, mut condition: F)
where
    F: FnMut() -> bool,
{
    let start = Instant::now();
    loop {
        if condition() {
            return;
        }
        if start.elapsed() > timeout {
            panic!("timed out after {timeout:?} waiting for {label}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A local HTTP server that answers every request after `delay`; it gives the
/// tests a destination that needs no internet access.
struct LocalHttp {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl LocalHttp {
    fn start(delay: Duration) -> std::io::Result<LocalHttp> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
                        let mut buf = [0u8; 4096];
                        let _ = stream.read(&mut buf);
                        if !delay.is_zero() {
                            std::thread::sleep(delay);
                        }
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        );
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(LocalHttp {
            port,
            stop,
            handle: Some(handle),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }
}

impl Drop for LocalHttp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Send one plain HTTP request through the core's mixed port.
fn proxy_get(proxy_port: u16, target: &str, host: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", proxy_port))?;
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nUser-Agent: flclash-rs-test\r\n\r\n"
    )?;
    stream.flush()?;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// PIDs of processes whose command line mentions `arg`.
fn pids_with_arg(arg: &Path) -> Vec<u32> {
    let needle = arg.to_string_lossy().into_owned();
    let mut pids = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return pids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let cmdline = String::from_utf8_lossy(&raw);
        if cmdline.split('\0').any(|part| part == needle) {
            pids.push(pid);
        }
    }
    pids
}

struct LiveEnv {
    _temp: tempfile::TempDir,
    paths: Paths,
    store: Arc<Store>,
    engine: Engine,
    http: LocalHttp,
    mixed_port: u16,
}

impl Drop for LiveEnv {
    fn drop(&mut self) {
        self.engine.shutdown();
    }
}

/// Build a temp data dir with the real profile, a free mixed port and an
/// engine connected to a freshly spawned Concord core. Returns `None` (after
/// printing `SKIP:`) when the prerequisites are missing.
fn setup_live(label: &str) -> Option<LiveEnv> {
    let Some(bin) = resolve_bin() else {
        eprintln!("SKIP: concord binary not found (set FLCLASH_RS_CORE)");
        return None;
    };
    let Some(real_profile) = real_profile_path() else {
        eprintln!("SKIP: real FlClash profile not found (set FLCLASH_RS_TEST_PROFILE)");
        return None;
    };
    let temp = tempfile::tempdir().expect("tempdir");
    let mut paths = Paths::discover().with_data_dir(temp.path());
    paths.core_bin = Some(bin);
    // Keep the socket inside the temp dir: no collisions with other tests and
    // easy cleanup verification.
    paths.socket_path = temp.path().join("core.sock");
    paths.ensure_dirs().expect("ensure dirs");
    if !paths.ensure_geo() {
        eprintln!("SKIP: geo databases unavailable (GEOIP.metadb / GEOSITE.dat)");
        return None;
    }
    let store = Arc::new(Store::open(&paths.database_path).expect("open store"));
    let mut yaml = std::fs::read_to_string(&real_profile).expect("read real profile");
    // The real profile pins the DNS listener to 127.0.0.1:1053 (FlClash's
    // default) which the user's running FlClash instance may already own;
    // move it to a free port for an isolated test run.
    let dns_port = free_port();
    yaml = yaml
        .replace(
            "listen: '127.0.0.1:1053'",
            &format!("listen: '127.0.0.1:{dns_port}'"),
        )
        .replace(
            "listen: \"127.0.0.1:1053\"",
            &format!("listen: \"127.0.0.1:{dns_port}\""),
        )
        .replace(
            "listen: 127.0.0.1:1053",
            &format!("listen: 127.0.0.1:{dns_port}"),
        );
    // Serve the profile's rule-providers from FlClash's on-disk cache so the
    // core needs no network/DNS for them (and `dns` stays on its own port).
    seed_rule_providers(&paths, &yaml);
    let profile = Profile {
        id: 1,
        label: "live".to_string(),
        kind: ProfileType::File,
        order: 0,
        ..Default::default()
    };
    store.upsert_profile(&profile).expect("upsert profile");
    flclash_core::profile::write_profile_file(&paths, 1, &yaml).expect("write profile file");
    let mixed_port = free_port();
    let http = LocalHttp::start(Duration::ZERO).expect("local http server");
    let mut settings = AppSettings::default();
    settings.mixed_port = mixed_port;
    settings.current_profile_id = Some(1);
    settings.dashboard_exit_address = false;
    settings.log_level = LogLevel::Debug;
    settings.delay_test_url = http.url("/");
    settings.delay_test_timeout_ms = 2000;
    store.save_settings(&settings).expect("save settings");
    eprintln!("[live:{label}] temp={} socket={}", temp.path().display(), paths.socket_path.display());
    let engine = Engine::new(paths.clone(), Arc::clone(&store));
    Some(LiveEnv {
        _temp: temp,
        paths,
        store,
        engine,
        http,
        mixed_port,
    })
}

fn connect_and_wait(env: &LiveEnv) {
    env.engine.connect();
    wait_until(
        Duration::from_secs(40),
        "core connected + initialized",
        || {
            let snapshot = env.engine.snapshot();
            snapshot.connected
                && snapshot.core_running
                && snapshot.core.is_some()
                && snapshot.engine.state == EngineState::Initialized
        },
    );
    let snapshot = env.engine.snapshot();
    let core = snapshot.core.clone().expect("core hello info");
    eprintln!(
        "[live] connected: version={} platform={} engine={} protocol={}",
        core.version, core.platform, core.engine, core.protocol
    );
    assert!(!core.version.is_empty(), "core.hello version should be set");
    assert_eq!(core.protocol, 1, "core protocol should be 1");
    assert!(snapshot.last_seen.is_some(), "watch/heartbeat should set last_seen");
}

fn wait_engine_running(env: &LiveEnv, timeout: Duration) {
    let start = Instant::now();
    loop {
        let snapshot = env.engine.snapshot();
        if snapshot.engine.state == EngineState::Running {
            return;
        }
        if start.elapsed() > timeout {
            panic!(
                "timed out after {timeout:?} waiting for engine Running: {}",
                snapshot_summary(&snapshot)
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ---------------------------------------------------------------------------
// Test 1: full end-to-end acceptance against the real Concord core
// ---------------------------------------------------------------------------

#[test]
fn engine_live_end_to_end() {
    let Some(env) = setup_live("e2e") else {
        return;
    };
    let engine = &env.engine;

    // --- 1. connect: hello + init + watches populate ------------------------
    connect_and_wait(&env);
    let snapshot = engine.snapshot();
    assert!(snapshot.engine.state == EngineState::Initialized);
    assert!(snapshot.general.is_none(), "no config applied yet");
    assert!(snapshot.proxy_groups.groups.is_empty(), "no groups before apply");

    // --- 2. apply_profile + start ------------------------------------------
    engine.apply_profile(1, true);
    wait_engine_running(&env, Duration::from_secs(90));

    let snapshot = engine.snapshot();
    eprintln!(
        "[live:e2e] running: {}",
        snapshot_summary(&snapshot)
    );
    assert!(snapshot.connected, "still connected");
    let general = snapshot.general.clone().expect("general state populated");
    assert_eq!(
        general.mixed_port, env.mixed_port,
        "config general should reflect settings.mixed_port; general={general:?}"
    );
    assert!(
        !snapshot.proxy_groups.groups.is_empty(),
        "proxy groups should be populated after apply: {}",
        snapshot_summary(&snapshot)
    );
    assert!(!snapshot.proxy_groups.nodes.is_empty(), "nodes should be populated");
    let group_names: Vec<&str> = snapshot
        .proxy_groups
        .groups
        .iter()
        .map(|g| g.name.as_str())
        .collect();
    eprintln!(
        "[live:e2e] groups={:?} nodes={} mode={:?} selections={:?}",
        group_names,
        snapshot.proxy_groups.nodes.len(),
        general.mode,
        general.selections
    );
    // The real profile's `applications` rule-set must load in Working mode:
    // no error notices / faults (the old Merged-mode apply failed here).
    assert!(
        !snapshot
            .notices
            .iter()
            .any(|n| n.level == NoticeLevel::Error),
        "no error notices after apply: {:?}",
        snapshot.notices
    );
    assert!(
        snapshot.engine.faults.is_empty(),
        "no engine faults: {:?}",
        snapshot.engine.faults
    );

    // Mixed port accepts TCP connections.
    let probe = TcpStream::connect_timeout(
        &format!("127.0.0.1:{}", env.mixed_port).parse().expect("addr"),
        Duration::from_secs(5),
    );
    assert!(probe.is_ok(), "mixed port {} should accept TCP", env.mixed_port);
    drop(probe);

    // --- 3. traffic watch + connection/log/dns watches ----------------------
    // A request through the mixed port to the local HTTP server: the server
    // waits 1.2s before answering, so the connection is observable as active.
    let slow = LocalHttp::start(Duration::from_millis(1200)).expect("slow local http");
    let target = slow.url("/slow");
    let host = format!("127.0.0.1:{}", slow.port);
    let proxy_port = env.mixed_port;
    let request = std::thread::spawn(move || proxy_get(proxy_port, &target, &host));

    let mut saw_active = false;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        let snapshot = engine.snapshot();
        if !snapshot.connections.is_empty() {
            assert_eq!(
                snapshot.conn_stats.open,
                snapshot.connections.len() as u64,
                "conn_stats.open should track the active list"
            );
            let connection = &snapshot.connections[0];
            eprintln!(
                "[live:e2e] active connection: id={} host={:?} destination={} rule={:?}",
                connection.id,
                connection.host,
                connection.destination(),
                connection.rule
            );
            saw_active = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(saw_active, "connection.watch should report the active connection");

    let response = request.join().expect("request thread").expect("through-proxy request");
    assert!(
        response.starts_with("HTTP/1.1 200") || response.contains(" 200 "),
        "mixed port request should succeed, got: {response:?}"
    );
    wait_until(Duration::from_secs(10), "active connection closes", || {
        let snapshot = engine.snapshot();
        snapshot.connections.is_empty() && snapshot.conn_stats.open == 0
    });

    // Traffic watch: totals grow and history is populated.
    wait_until(Duration::from_secs(10), "traffic watch samples", || {
        let snapshot = engine.snapshot();
        snapshot.traffic.total_up + snapshot.traffic.total_down > 0
            && !snapshot.traffic_history.is_empty()
    });
    wait_until(Duration::from_secs(8), "traffic history grows", || {
        engine.snapshot().traffic_history.len() >= 2
    });
    let snapshot = engine.snapshot();
    eprintln!(
        "[live:e2e] traffic: up={} down={} history={} logs={} dns={}",
        snapshot.traffic.up,
        snapshot.traffic.down,
        snapshot.traffic_history.len(),
        snapshot.logs.len(),
        snapshot.dns_entries.len()
    );
    assert!(snapshot.traffic_history.len() <= 180, "traffic history capped at 180");

    // Log watch: the core emits logs (config/engine messages at debug level).
    wait_until(Duration::from_secs(10), "log.watch entries", || {
        !engine.snapshot().logs.is_empty()
    });
    let snapshot = engine.snapshot();
    assert!(snapshot.logs.len() <= 2000, "log ring capped at 2000");
    if let Some(last) = snapshot.logs.back() {
        eprintln!("[live:e2e] last log: [{:?}] {}", last.level, last.text);
    }

    // DNS watch: resolve a hostname through the proxy (localhost is resolved
    // by the core's DNS module before the rule matches).
    let dns_target = format!("http://localhost:{}/dns", env.http.port);
    let _ = proxy_get(env.mixed_port, &dns_target, &format!("localhost:{}", env.http.port));
    if engine.snapshot().dns_entries.is_empty() {
        // Fall back to a real domain (resolvable in this environment).
        let _ = proxy_get(
            env.mixed_port,
            "http://rule.dy.moeazusa.app/rules/applications.txt",
            "rule.dy.moeazusa.app",
        );
    }
    wait_until(Duration::from_secs(10), "dns.watch entries", || {
        !engine.snapshot().dns_entries.is_empty()
    });
    let snapshot = engine.snapshot();
    assert!(snapshot.dns_entries.len() <= 1000, "dns ring capped at 1000");
    if let Some(entry) = snapshot.dns_entries.back() {
        eprintln!(
            "[live:e2e] last dns: host={} qtype={:?} answers={}",
            entry.domain, entry.qtype, entry.answers.len()
        );
    }

    // --- 4. select_proxy ----------------------------------------------------
    let snapshot = engine.snapshot();
    // Prefer a Selector group with at least two candidates and a current pick.
    let target_group = snapshot
        .proxy_groups
        .groups
        .iter()
        .find(|g| {
            g.kind.eq_ignore_ascii_case("Selector")
                && g.all.as_ref().map(|a| a.len()).unwrap_or(0) >= 2
        })
        .or_else(|| {
            snapshot.proxy_groups.groups.iter().find(|g| {
                g.all.as_ref().map(|a| a.len()).unwrap_or(0) >= 2 && g.name != "GLOBAL"
            })
        })
        .or_else(|| {
            snapshot.proxy_groups.groups.iter().find(|g| {
                g.all.as_ref().map(|a| a.len()).unwrap_or(0) >= 2
            })
        })
        .expect("a proxy group with at least two candidates");
    let group_name = target_group.name.clone();
    let candidates = target_group.all.clone().unwrap_or_default();
    let previous = target_group.now.clone();
    let target = candidates
        .iter()
        .find(|candidate| Some(*candidate) != previous.as_ref())
        .cloned()
        .expect("a candidate different from the current selection");
    eprintln!(
        "[live:e2e] select_proxy: group={group_name} previous={previous:?} -> {target}"
    );
    engine.select_proxy(&group_name, &target);
    wait_until(
        Duration::from_secs(15),
        "select_proxy reflected in snapshot",
        || {
            let snapshot = engine.snapshot();
            let selected = snapshot
                .general
                .as_ref()
                .and_then(|g| g.selections.get(&group_name).cloned());
            let now = snapshot
                .proxy_groups
                .groups
                .iter()
                .find(|g| g.name == group_name)
                .and_then(|g| g.now.clone());
            selected.as_deref() == Some(target.as_str()) && now.as_deref() == Some(target.as_str())
        },
    );
    // ... and persisted into the profile's selectedMap in the store.
    let persisted = env
        .store
        .get_profile(1)
        .expect("get profile")
        .expect("profile exists")
        .selected_map;
    assert_eq!(
        persisted.get(&group_name).map(String::as_str),
        Some(target.as_str()),
        "selected_map persisted: {persisted:?}"
    );
    let snapshot = engine.snapshot();
    eprintln!(
        "[live:e2e] after select: group.now={:?} selections[group]={:?}",
        snapshot
            .proxy_groups
            .groups
            .iter()
            .find(|g| g.name == group_name)
            .and_then(|g| g.now.clone()),
        snapshot
            .general
            .as_ref()
            .and_then(|g| g.selections.get(&group_name)),
    );

    // --- 5. test_delays -----------------------------------------------------
    // DIRECT against the local HTTP server must succeed; one real node will
    // typically fail/time out (no internet in this environment) but must still
    // produce a history record.
    let node_name = engine
        .snapshot()
        .proxy_groups
        .nodes
        .iter()
        .find(|n| !n.name.is_empty() && n.name != "DIRECT" && n.name != "REJECT")
        .map(|n| n.name.clone());
    let mut delay_targets = vec!["DIRECT".to_string()];
    if let Some(node) = &node_name {
        delay_targets.push(node.clone());
    }
    let delay_url = env.http.url("/delay");
    let before = engine.snapshot().proxy_states.get("DIRECT").map(|s| s.history.len()).unwrap_or(0);
    eprintln!("[live:e2e] test_delays: targets={delay_targets:?} url={delay_url}");
    engine.test_delays(delay_targets.clone(), Some(delay_url), Some(1500));
    wait_until(Duration::from_secs(25), "delay test results merged", || {
        let snapshot = engine.snapshot();
        let direct_done = snapshot
            .proxy_states
            .get("DIRECT")
            .map(|s| s.history.len() > before)
            .unwrap_or(false);
        let all_done = delay_targets.iter().all(|name| {
            snapshot
                .proxy_states
                .get(name)
                .map(|s| !s.history.is_empty())
                .unwrap_or(false)
        });
        direct_done && all_done && snapshot.testing.is_empty()
    });
    let snapshot = engine.snapshot();
    let direct_state = snapshot.proxy_states.get("DIRECT").expect("DIRECT proxy state");
    let direct_delay = direct_state.history.last().map(|r| r.delay).unwrap_or(-99);
    eprintln!(
        "[live:e2e] delay DIRECT={direct_delay} alive={} history={:?} testing={:?}",
        direct_state.alive,
        direct_state.history.iter().map(|r| r.delay).collect::<Vec<_>>(),
        snapshot.testing
    );
    assert!(
        direct_delay >= 0,
        "DIRECT delay to local server should be non-negative, got {direct_delay}"
    );
    assert!(direct_state.alive, "DIRECT should be reported alive");
    if let Some(node) = &node_name {
        let state = snapshot.proxy_states.get(node).expect("node proxy state");
        eprintln!(
            "[live:e2e] delay node {node}={:?} alive={}",
            state.history.last().map(|r| r.delay),
            state.alive
        );
        assert!(!state.history.is_empty(), "node delay history should be recorded");
    }

    // --- 6. set_mode --------------------------------------------------------
    let mode_before = engine.snapshot().general.as_ref().map(|g| g.mode);
    let next_mode = match mode_before {
        Some(CoreMode::Global) => CoreMode::Rule,
        _ => CoreMode::Global,
    };
    eprintln!("[live:e2e] set_mode: {mode_before:?} -> {next_mode:?}");
    engine.set_mode(next_mode);
    wait_until(Duration::from_secs(15), "set_mode applied", || {
        let snapshot = engine.snapshot();
        snapshot.general.as_ref().map(|g| g.mode) == Some(next_mode)
            && snapshot.engine.state == EngineState::Running
    });
    let saved = env.store.load_settings().expect("load settings");
    assert_eq!(saved.mode, next_mode, "settings.mode persisted");
    let snapshot = engine.snapshot();
    assert!(
        !snapshot
            .notices
            .iter()
            .any(|n| n.level == NoticeLevel::Error && n.text.contains("模式")),
        "no mode-switch notice: {:?}",
        snapshot.notices
    );
    // Note: switching mode may restart listeners; the engine must stay Running.
    assert_eq!(snapshot.engine.state, EngineState::Running);
    // Put the mode back so later steps run under rule mode.
    let restore = match mode_before {
        Some(mode) => mode,
        None => CoreMode::Rule,
    };
    engine.set_mode(restore);
    wait_until(Duration::from_secs(15), "set_mode restored", || {
        engine.snapshot().general.as_ref().map(|g| g.mode) == Some(restore)
    });
    wait_engine_running(&env, Duration::from_secs(30));

    // --- 7. reset_traffic / refresh_states / update_geo validation ----------
    engine.reset_traffic();
    wait_until(Duration::from_secs(10), "traffic reset", || {
        let snapshot = engine.snapshot();
        snapshot.traffic.total_up == 0
            && snapshot.traffic.total_down == 0
            && snapshot.traffic_history.is_empty()
    });

    engine.refresh_states();
    // Give the worker a moment to run the refresh; state map still consistent.
    std::thread::sleep(Duration::from_millis(300));
    let snapshot = engine.snapshot();
    assert!(
        snapshot.proxy_states.contains_key("DIRECT"),
        "refresh_states should keep proxy states populated"
    );

    // update_geo with an invalid kind is rejected with an Error notice (no
    // network involved).
    let notices_before = engine.snapshot().notices.len();
    engine.update_geo("BOGUS");
    wait_until(Duration::from_secs(10), "update_geo error notice", || {
        let snapshot = engine.snapshot();
        snapshot.notices.len() > notices_before
            && snapshot
                .notices
                .iter()
                .any(|n| n.level == NoticeLevel::Error && n.text.contains("地理"))
    });
    let snapshot = engine.snapshot();
    let seqs: Vec<u64> = snapshot.notices.iter().map(|n| n.seq).collect();
    let mut sorted = seqs.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(seqs, sorted, "notice seq must be strictly increasing: {seqs:?}");

    // --- 7b. stop/start/reapply + auxiliary commands ------------------------
    engine.stop_engine();
    wait_until(Duration::from_secs(15), "engine stopped (configured)", || {
        engine.snapshot().engine.state == EngineState::Configured
    });
    eprintln!("[live:e2e] stop_engine: state={:?}", engine.snapshot().engine.state);
    engine.start_engine();
    wait_engine_running(&env, Duration::from_secs(20));
    // reapply reloads settings + profile and restarts the engine because it
    // was running; the engine must come back to Running.
    engine.reapply();
    wait_engine_running(&env, Duration::from_secs(20));
    eprintln!("[live:e2e] stop/start/reapply ok");
    // Auxiliary commands must not panic or surface error notices.
    let notices_before = engine.snapshot().notices.len();
    engine.close_connection(u64::MAX);
    engine.clear_dns_cache();
    engine.flush_fake_ip();
    std::thread::sleep(Duration::from_millis(400));
    let new_errors: Vec<String> = engine
        .snapshot()
        .notices
        .iter()
        .skip(notices_before)
        .filter(|n| n.level == NoticeLevel::Error)
        .map(|n| n.text.clone())
        .collect();
    assert!(
        new_errors.is_empty(),
        "auxiliary commands produced error notices: {new_errors:?}"
    );
    eprintln!("[live:e2e] auxiliary commands ok");

    // --- 8. shutdown: stop engine, SIGTERM core, release socket, no orphans -
    let socket = env.paths.socket_path.clone();
    let pids_before = pids_with_arg(&socket);
    eprintln!("[live:e2e] core pids before shutdown: {pids_before:?}");
    assert_eq!(pids_before.len(), 1, "exactly one core process owns the socket");
    let before_shutdown = Instant::now();
    engine.shutdown();
    let snapshot = engine.snapshot();
    assert!(!snapshot.connected, "disconnected after shutdown");
    assert!(!snapshot.core_running, "core no longer running after shutdown");
    assert!(
        snapshot.engine.state != EngineState::Running,
        "engine stopped after shutdown: {:?}",
        snapshot.engine
    );
    wait_until(Duration::from_secs(10), "core process exits", || {
        pids_with_arg(&socket).is_empty()
    });
    wait_until(Duration::from_secs(5), "socket file removed", || {
        !socket.exists()
    });
    eprintln!(
        "[live:e2e] shutdown complete in {:?}; no orphan core, socket removed",
        before_shutdown.elapsed()
    );
    // Idempotent: a second shutdown/disconnect must not panic or error.
    engine.shutdown();
    engine.disconnect();
    assert!(!engine.snapshot().connected);
    eprintln!("[live:e2e] PASS");
}

// ---------------------------------------------------------------------------
// Test 2: probe exact request/response shapes for core-data's profile RPCs
// ---------------------------------------------------------------------------

#[test]
fn core_profile_rpc_shapes() {
    let Some(env) = setup_live("shapes") else {
        return;
    };
    connect_and_wait(&env);
    let api = env.engine.api();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let config_path = env.paths.config_path.clone();
    let profile_path = env.paths.profile_file(1);
    let yaml = std::fs::read_to_string(&profile_path).expect("read profile");
    let built = flclash_core::profile::build_config(
        &env.store.load_settings().expect("settings"),
        &yaml,
    )
    .expect("build config");
    flclash_core::profile::write_config(&env.paths, &built).expect("write config");

    rt.block_on(async {
        // config.validate: profile{path} → {issues:[{message,path?,line?,column?}]}
        let validate_params = serde_json::json!({
            "profile": {"path": profile_path.to_string_lossy()},
        });
        let validate = api.rpc("config.validate", validate_params.clone()).await;
        println!("PROBE config.validate params={validate_params}");
        match &validate {
            Ok(value) => println!(
                "PROBE config.validate OK = {}",
                serde_json::to_string(&value).unwrap_or_default()
            ),
            Err(err) => println!("PROBE config.validate ERR = {err:?}"),
        }

        // Same, on the built working config (should have zero issues).
        let validate_working = serde_json::json!({
            "profile": {"path": config_path.to_string_lossy()},
        });
        match api.rpc("config.validate", validate_working.clone()).await {
            Ok(value) => println!(
                "PROBE config.validate(working) OK = {}",
                serde_json::to_string(&value).unwrap_or_default()
            ),
            Err(err) => println!("PROBE config.validate(working) ERR = {err:?}"),
        }

        // convert.subscription: profile{path} → {proxies:[...]}
        let convert_params = serde_json::json!({
            "profile": {"path": profile_path.to_string_lossy()},
        });
        match api.rpc("convert.subscription", convert_params.clone()).await {
            Ok(value) => {
                let proxies = value
                    .get("proxies")
                    .and_then(|p| p.as_array())
                    .cloned()
                    .unwrap_or_default();
                let first = proxies
                    .first()
                    .map(|p| {
                        let mut keys: Vec<String> = p
                            .as_object()
                            .map(|o| o.keys().cloned().collect())
                            .unwrap_or_default();
                        keys.sort();
                        keys
                    })
                    .unwrap_or_default();
                println!(
                    "PROBE convert.subscription params={convert_params} OK proxies={} first_keys={first:?} first={}",
                    proxies.len(),
                    proxies
                        .first()
                        .map(|p| serde_json::to_string(p).unwrap_or_default())
                        .unwrap_or_default()
                );
            }
            Err(err) => println!("PROBE convert.subscription ERR = {err:?}"),
        }

        // convert.subscription on a share-link profile (not Clash YAML).
        let links_path = env.paths.profile_file(2);
        if std::fs::write(
            &links_path,
            "ss://YWVzLTI1Ni1nY206cGFzc3dvcmQ@1.2.3.4:8388#SS-Node\ntrojan://password@example.com:443?sni=example.com#Trojan-Node\n",
        )
        .is_ok()
        {
            let convert2_params = serde_json::json!({
                "profile": {"path": links_path.to_string_lossy()},
            });
            match api.rpc("convert.subscription", convert2_params.clone()).await {
                Ok(value) => println!(
                    "PROBE convert.subscription(links) params={convert2_params} OK = {}",
                    serde_json::to_string(&value).unwrap_or_default()
                ),
                Err(err) => println!("PROBE convert.subscription(links) ERR = {err:?}"),
            }
        }

        // config.decrypt: profile{path} + key (+ optional output{inline:true})
        let decrypt_params = serde_json::json!({
            "profile": {"path": profile_path.to_string_lossy()},
            "key": "test-key",
        });
        match api.rpc("config.decrypt", decrypt_params.clone()).await {
            Ok(value) => println!(
                "PROBE config.decrypt params={decrypt_params} OK = {}",
                serde_json::to_string(&value)
                    .unwrap_or_default()
                    .chars()
                    .take(400)
                    .collect::<String>()
            ),
            Err(err) => println!("PROBE config.decrypt params={decrypt_params} ERR = {err:?}"),
        }

        // Error-shape probes for the same methods (missing path / bad key).
        let bad_validate = serde_json::json!({"profile": {"path": "/nonexistent/nope.yaml"}});
        println!(
            "PROBE config.validate(missing) = {:?}",
            api.rpc("config.validate", bad_validate).await
        );
        let bad_convert = serde_json::json!({"profile": {"path": "/nonexistent/nope.yaml"}});
        println!(
            "PROBE convert.subscription(missing) = {:?}",
            api.rpc("convert.subscription", bad_convert).await
        );
    });

    env.engine.shutdown();
    eprintln!("[live:shapes] PASS");
}
