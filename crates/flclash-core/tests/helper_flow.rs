//! End-to-end test for the privileged-helper core start/stop path (task-16).
//!
//! Run with:
//!   cargo test -p flclash-core --test helper_flow -- --nocapture --test-threads=1
//!
//! The test runs the real `flclash-rs-helper` binary in its non-root test mode
//! (`run --socket ... --owner-uid ... --owner-gid ... --core ...`) against the
//! real `concord` binary and a minimal profile, then verifies that:
//! - `helper::status()` reports `NotInstalled` / `can_use() == false` before the
//!   helper is started (the direct-spawn fallback path);
//! - `Engine::apply_profile(.., true)` starts the core *through* the helper
//!   (logged `pid=`, core alive, mixed port accepting TCP, engine Running);
//! - `stop_engine` keeps the core alive, `disconnect` stops it through the
//!   helper (core pid gone from `/proc`), and `shutdown` leaves no core, no
//!   socket and no helper process behind.
//!
//! The test skips gracefully (prints `SKIP:` and returns) when the helper
//! binary, the concord binary or the user runtime dir is unavailable.
//!
//! Note: the test mutates process environment variables (helper socket/unit,
//! core path, data dir, `XDG_RUNTIME_DIR`), so it is a single `#[test]` and is
//! intended to run with `--test-threads=1`.

use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use flclash_core::engine::Engine;
use flclash_core::helper::{self, HelperState};
use flclash_core::model::*;
use flclash_core::paths::{self, Paths};
use flclash_core::store::Store;

const MIXED_PORT: u16 = 17896;
const DNS_PORT: u16 = 11056;

// ---------------------------------------------------------------------------
// Discovery / small utilities
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Resolve the `concord` binary: `FLCLASH_RS_CORE`, then the shared discovery
/// helper, then the known dev build locations.
fn resolve_core_bin() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("FLCLASH_RS_CORE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(path) = paths::discover_core_bin() {
        return Some(path);
    }
    let root = repo_root();
    [
        root.join("../FlClash/concord/target/debug/concord"),
        root.join("../FlClash/concord/target/release/concord"),
        PathBuf::from("/home/chanlim/deepseek-harness/FlClash/concord/target/debug/concord"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// Resolve the `flclash-rs-helper` binary: `FLCLASH_RS_HELPER_BIN`, the
/// workspace target dir, then a sibling of the concord binary.
fn resolve_helper_bin(core_bin: &Path) -> Option<PathBuf> {
    if let Ok(path) = std::env::var("FLCLASH_RS_HELPER_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"));
    let mut candidates = vec![
        target.join("debug/flclash-rs-helper"),
        target.join("release/flclash-rs-helper"),
    ];
    if let Some(dir) = core_bin.parent() {
        candidates.push(dir.join("flclash-rs-helper"));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn read_log(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn log_tail(log: &str, lines: usize) -> String {
    let all: Vec<&str> = log.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Whether `pid` is a live (non-zombie) process according to `/proc`.
fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(_) => return false,
    };
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next());
    !matches!(state, Some("Z") | Some("X") | Some("x"))
}

fn cmdline_of(pid: u32) -> String {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', " "))
        .unwrap_or_default()
}

/// Scan `/proc` for processes whose command line mentions `needle`.
fn processes_matching(needle: &str) -> Vec<u32> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    let self_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let cmdline = cmdline_of(pid);
        if !cmdline.is_empty() && cmdline.contains(needle) {
            found.push(pid);
        }
    }
    found
}

fn parse_pid_from_log(log: &str) -> Option<u32> {
    for line in log.lines() {
        let Some(rest) = line.split("pid=").nth(1) else {
            continue;
        };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(pid) = digits.parse::<u32>() {
            return Some(pid);
        }
    }
    None
}

fn wait_child_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return true,
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn tcp_connect_ok(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok()
}

fn wait_engine_running(engine: &Engine, timeout: Duration) -> bool {
    wait_until(timeout, || {
        engine.snapshot().engine.state == EngineState::Running
    })
}

fn drain_engine_notices(engine: &Engine) -> Vec<String> {
    engine
        .snapshot()
        .notices
        .iter()
        .map(|notice| format!("[{:?}] {}", notice.level, notice.text))
        .collect()
}

/// Cleanup guard: always tears down the engine, the helper, the core pid and
/// both sockets, even when an assertion panics. Prints the helper log tail when
/// unwinding through a panic so failures are diagnosable from the test output.
struct Cleanup {
    engine: Option<Engine>,
    helper: Option<Child>,
    core_pid: Option<u32>,
    helper_socket: PathBuf,
    runtime_socket: PathBuf,
    log_path: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(engine) = self.engine.take() {
            engine.shutdown();
        }
        if let Some(pid) = self.core_pid.take() {
            if !wait_until(Duration::from_secs(5), || !pid_alive(pid)) {
                // Best-effort: the helper is normally the one that owns the
                // core, but never leave a stray test core behind.
                let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                if !wait_until(Duration::from_secs(2), || !pid_alive(pid)) {
                    let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
                    let _ = wait_until(Duration::from_secs(1), || !pid_alive(pid));
                }
            }
        }
        if let Some(mut helper) = self.helper.take() {
            let helper_pid = helper.id();
            // SAFETY: plain SIGTERM to our own test helper child.
            let _ = unsafe { libc::kill(helper_pid as libc::pid_t, libc::SIGTERM) };
            if !wait_child_exit(&mut helper, Duration::from_secs(5)) {
                eprintln!("[helper_flow] helper {helper_pid} ignored SIGTERM; sending SIGKILL");
                let _ = helper.kill();
                let _ = helper.wait();
            }
        }
        let _ = std::fs::remove_file(&self.runtime_socket);
        let _ = std::fs::remove_file(&self.helper_socket);
        if std::thread::panicking() {
            let log = read_log(&self.log_path);
            if !log.is_empty() {
                eprintln!("[helper_flow] ---- helper log tail ----\n{}", log_tail(&log, 40));
            }
        }
    }
}

/// Build the minimal profile YAML used by the helper E2E run: no proxies, a
/// single select group over DIRECT, mixed port 17896, DNS on 127.0.0.1:11056,
/// TUN disabled (no privileges needed for traffic in this test).
fn minimal_profile_yaml() -> String {
    format!(
        "\
mixed-port: {MIXED_PORT}
allow-lan: false
mode: rule
log-level: info
ipv6: false
dns:
  enable: true
  listen: 127.0.0.1:{DNS_PORT}
  enhanced-mode: fake-ip
  fake-ip-range: 198.18.0.1/16
  default-nameserver:
    - 223.5.5.5
  nameserver:
    - 223.5.5.5
tun:
  enable: false
proxies: []
proxy-groups:
  - name: TEST
    type: select
    proxies:
      - DIRECT
rules:
  - MATCH,TEST
"
    )
}

// ---------------------------------------------------------------------------
// E2E test
// ---------------------------------------------------------------------------

#[test]
fn helper_flow_end_to_end() {
    let Some(core_bin) = resolve_core_bin() else {
        eprintln!("SKIP: concord binary not found (set FLCLASH_RS_CORE)");
        return;
    };
    let Some(helper_bin) = resolve_helper_bin(&core_bin) else {
        eprintln!(
            "SKIP: flclash-rs-helper binary not found (build with `cargo build -p flclash-helper --bin flclash-rs-helper`)"
        );
        return;
    };
    let uid = helper::current_uid();
    let gid = helper::current_gid();
    let runtime_dir = PathBuf::from(format!("/run/user/{uid}"));
    if !runtime_dir.is_dir() {
        eprintln!("SKIP: user runtime dir {} is unavailable", runtime_dir.display());
        return;
    }

    // --- 1. Temp layout + environment ---------------------------------------
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let data_dir = root.join("data");
    let helper_socket = root.join("helper.sock");
    let helper_unit = root.join("nonexistent.service");
    let helper_log_path = root.join("helper.log");
    let runtime_socket = runtime_dir.join(format!("flclash-rs-core-helper-e2e-{}.sock", std::process::id()));

    // These must be set before any `helper::status()` / `Paths::discover()` call.
    std::env::set_var("FLCLASH_RS_HELPER_SOCKET", &helper_socket);
    std::env::set_var("FLCLASH_RS_HELPER_UNIT", &helper_unit);
    std::env::set_var("FLCLASH_RS_CORE", &core_bin);
    std::env::set_var("FLCLASH_RS_DATA_DIR", &data_dir);
    std::env::set_var("XDG_RUNTIME_DIR", &runtime_dir);

    eprintln!(
        "[helper_flow] core={} helper={} uid={uid} gid={gid} socket={}",
        core_bin.display(),
        helper_bin.display(),
        runtime_socket.display()
    );

    // --- 2. Direct-spawn fallback: helper not installed yet ------------------
    let before = helper::status();
    assert_eq!(
        before.state,
        HelperState::NotInstalled,
        "before starting the helper, status should be NotInstalled (got {:?}, socket_present={}, installed={}, last_error={:?})",
        before.state,
        before.socket_present,
        before.installed,
        before.last_error
    );
    assert!(!before.can_use(), "NotInstalled helper must not be usable");

    // --- 3. Start the real helper in non-root test mode ----------------------
    let log_file = std::fs::File::create(&helper_log_path).expect("create helper log");
    let log_for_stdout = log_file.try_clone().expect("clone helper log");
    let helper = Command::new(&helper_bin)
        .arg("run")
        .arg("--socket")
        .arg(&helper_socket)
        .arg("--owner-uid")
        .arg(uid.to_string())
        .arg("--owner-gid")
        .arg(gid.to_string())
        .arg("--core")
        .arg(&core_bin)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_for_stdout))
        .stderr(Stdio::from(log_file))
        .spawn()
        .unwrap_or_else(|err| panic!("failed to spawn {}: {err}", helper_bin.display()));

    let mut cleanup = Cleanup {
        engine: None,
        helper: Some(helper),
        core_pid: None,
        helper_socket: helper_socket.clone(),
        runtime_socket: runtime_socket.clone(),
        log_path: helper_log_path.clone(),
    };

    // A placeholder helper stub (`main.rs` printing "not implemented yet") can
    // exist in the workspace before the real daemon lands; skip rather than
    // failing on it.
    {
        let deadline = Instant::now() + Duration::from_millis(1500);
        loop {
            if let Some(child) = cleanup.helper.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    if read_log(&helper_log_path).contains("not implemented") {
                        eprintln!(
                            "SKIP: flclash-rs-helper is still the placeholder stub; build the real helper daemon first"
                        );
                        cleanup.helper = None;
                        return;
                    }
                    break;
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    let ready = wait_until(Duration::from_secs(20), || {
        helper::status().state == HelperState::Running
    });
    if !ready {
        let status = helper::status();
        panic!(
            "helper did not become usable within 20s: state={:?} socket_present={} installed={} last_error={:?}\n---- helper log ----\n{}",
            status.state,
            status.socket_present,
            status.installed,
            status.last_error,
            read_log(&helper_log_path)
        );
    }
    let running = helper::status();
    assert!(running.can_use(), "running helper must be usable");
    assert!(
        running.helper_core_sha256.is_some(),
        "helper should report the core sha256"
    );

    // --- 4. Engine + minimal profile -----------------------------------------
    let mut paths = Paths::discover().with_data_dir(&data_dir);
    paths.socket_path = runtime_socket.clone();
    paths.core_bin = Some(core_bin.clone());
    paths.ensure_dirs().expect("ensure dirs");
    if !paths.ensure_geo() {
        eprintln!("[helper_flow] note: geo databases unavailable; minimal profile does not need them");
    }
    assert!(
        runtime_socket.starts_with(&runtime_dir),
        "engine socket {} must live in {} for the helper to accept it",
        runtime_socket.display(),
        runtime_dir.display()
    );

    let store = Arc::new(Store::open(&paths.database_path).expect("open store"));
    let profile = Profile {
        id: 1,
        label: "helper-e2e".to_string(),
        kind: ProfileType::File,
        order: 0,
        ..Default::default()
    };
    store.upsert_profile(&profile).expect("upsert profile");
    flclash_core::profile::write_profile_file(&paths, 1, &minimal_profile_yaml())
        .expect("write profile file");

    let mut settings = AppSettings::default();
    settings.mixed_port = MIXED_PORT;
    settings.current_profile_id = Some(1);
    settings.dashboard_exit_address = false;
    settings.log_level = LogLevel::Debug;
    store.save_settings(&settings).expect("save settings");

    let engine = Engine::new(paths.clone(), Arc::clone(&store));
    cleanup.engine = Some(engine.clone());

    // --- 5. apply_profile + start: the core must come up via the helper ------
    eprintln!("[helper_flow] applying profile 1 and starting engine...");
    engine.apply_profile(1, true);
    let started = wait_engine_running(&engine, Duration::from_secs(60));
    if !started {
        let snapshot = engine.snapshot();
        panic!(
            "engine did not reach Running within 60s: connected={} core_running={} state={:?} notices={:?}\n---- helper log ----\n{}",
            snapshot.connected,
            snapshot.core_running,
            snapshot.engine.state,
            drain_engine_notices(&engine),
            read_log(&helper_log_path)
        );
    }
    let snapshot = engine.snapshot();
    assert!(snapshot.connected, "engine should be connected");
    assert!(snapshot.core_running, "core should be running");
    assert!(snapshot.core.is_some(), "core.hello snapshot should be populated");
    assert!(
        !snapshot.proxy_groups.groups.is_empty(),
        "proxy_groups should be populated (no groups in snapshot)"
    );
    eprintln!(
        "[helper_flow] engine running: groups={:?} nodes={} core={}",
        snapshot
            .proxy_groups
            .groups
            .iter()
            .map(|group| group.name.as_str())
            .collect::<Vec<_>>(),
        snapshot.proxy_groups.nodes.len(),
        snapshot
            .core
            .as_ref()
            .map(|core| core.version.as_str())
            .unwrap_or("?")
    );

    // The helper logged the core pid it started.
    let log = read_log(&helper_log_path);
    assert!(
        log.contains("started core") && log.contains("pid="),
        "helper log should contain the `started core ... pid=<pid>` line; helper log:\n{}",
        log_tail(&log, 40)
    );
    let core_pid = parse_pid_from_log(&log).unwrap_or_else(|| {
        panic!(
            "helper log has no `pid=` start line; helper log:\n{}",
            log_tail(&log, 40)
        )
    });
    cleanup.core_pid = Some(core_pid);
    eprintln!("[helper_flow] helper started core pid={core_pid}");
    assert!(
        pid_alive(core_pid),
        "core pid {core_pid} reported by the helper should be alive"
    );
    let core_cmdline = cmdline_of(core_pid);
    assert!(
        core_cmdline.contains(&runtime_socket.to_string_lossy().into_owned()),
        "core pid {core_pid} should have been launched with our IPC socket; cmdline: {core_cmdline}"
    );

    // Traffic entrypoint: the mixed port from settings must accept TCP.
    let mixed_ready = wait_until(Duration::from_secs(10), || tcp_connect_ok(MIXED_PORT));
    assert!(
        mixed_ready,
        "mixed port {MIXED_PORT} should accept TCP connections while the engine is running; notices={:?}",
        drain_engine_notices(&engine)
    );

    // --- 6. stop_engine keeps the core (helper owns it) ----------------------
    engine.stop_engine();
    let stopped = wait_until(Duration::from_secs(15), || {
        engine.snapshot().engine.state != EngineState::Running
    });
    assert!(
        stopped,
        "engine should leave Running after stop_engine; state={:?}",
        engine.snapshot().engine.state
    );
    assert!(
        pid_alive(core_pid),
        "core pid {core_pid} should stay alive after stop_engine (the helper owns it)"
    );

    // --- 7. disconnect stops the core through the helper ---------------------
    eprintln!("[helper_flow] disconnecting (helper should stop core pid {core_pid})...");
    engine.disconnect();
    let core_gone = wait_until(Duration::from_secs(15), || !pid_alive(core_pid));
    assert!(
        core_gone,
        "core pid {core_pid} should be gone after disconnect; helper log:\n{}",
        log_tail(&read_log(&helper_log_path), 40)
    );
    cleanup.core_pid = None;

    // --- 8. shutdown + helper teardown leaves nothing behind -----------------
    engine.shutdown();
    let socket_gone = wait_until(Duration::from_secs(5), || !runtime_socket.exists());
    assert!(
        socket_gone,
        "engine IPC socket {} should be removed after shutdown",
        runtime_socket.display()
    );

    // Stop the helper with SIGTERM and require a clean exit (SIGKILL fallback
    // only if it hangs, which is still reported as a failure by the asserts).
    let helper_pid = cleanup
        .helper
        .as_ref()
        .map(|child| child.id())
        .expect("helper child handle");
    // SAFETY: plain SIGTERM to our own test helper child.
    let _ = unsafe { libc::kill(helper_pid as libc::pid_t, libc::SIGTERM) };
    let helper_exited = match cleanup.helper.as_mut() {
        Some(child) => wait_child_exit(child, Duration::from_secs(8)),
        None => true,
    };
    if helper_exited {
        // Already reaped above; do not signal the pid again from Drop.
        cleanup.helper = None;
    }
    assert!(
        helper_exited,
        "helper {helper_pid} did not exit after SIGTERM; helper log:\n{}",
        log_tail(&read_log(&helper_log_path), 40)
    );
    let helpers_left = processes_matching(&helper_socket.to_string_lossy());
    let cores_left = processes_matching(&runtime_socket.to_string_lossy());
    assert!(
        helpers_left.is_empty(),
        "stray processes referencing the helper socket: {helpers_left:?}"
    );
    assert!(
        cores_left.is_empty(),
        "stray processes referencing the IPC socket: {cores_left:?}"
    );
    assert!(
        !helper_socket.exists(),
        "helper should remove its socket on shutdown: {}",
        helper_socket.display()
    );
    assert!(
        !runtime_socket.exists(),
        "runtime socket should be gone: {}",
        runtime_socket.display()
    );

    eprintln!("[helper_flow] PASS: helper-owned core started, stopped and cleaned up");
}
