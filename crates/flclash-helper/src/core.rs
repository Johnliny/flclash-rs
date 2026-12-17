//! Managed Concord core lifecycle: verification, spawning, stopping and reaping.
//!
//! The helper daemon spawns one core per [`CoreManager::start`] request. Each
//! core inherits the helper's environment, gets its session token on stdin and
//! runs in its own process group so that stopping the core also stops any
//! helpers it may have spawned. The unpinned/unprivileged modes exist so the
//! daemon can be exercised from a normal user account in tests.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::protocol::{validate_address, validate_token, StartResponse};

/// How long [`CoreManager::stop`] waits after `SIGTERM` before sending `SIGKILL`.
const STOP_GRACE: Duration = Duration::from_secs(3);
/// How often the stop loop polls `try_wait`.
const STOP_POLL: Duration = Duration::from_millis(20);
/// Number of recent core stderr lines kept for diagnostics.
const DIAGNOSTIC_LINES: usize = 32;

/// Static description of the core binary managed by a helper instance.
#[derive(Debug, Clone)]
pub struct CoreInfo {
    /// Canonical path of the Concord core binary.
    pub path: PathBuf,
    /// SHA-256 of the core binary (verified against the expected value when pinned).
    pub sha256: String,
    /// UID of the user allowed to talk to the helper; also the target uid when
    /// the helper runs as root.
    pub owner_uid: u32,
    /// GID paired with [`CoreInfo::owner_uid`].
    pub owner_gid: u32,
    /// Effective UID of the helper process.
    pub euid: u32,
    /// Whether the core SHA-256 was pinned at build time or via `--expected-sha`.
    pub pinned: bool,
}

/// A core process managed by the helper.
#[derive(Debug)]
pub struct ManagedCore {
    pub session_id: String,
    pub pid: u32,
    pub address: String,
    /// PID of the unprivileged host that started the core (from `SO_PEERCRED`).
    pub host_pid: Option<u32>,
    pub child: Child,
    pub started_at: Instant,
}

/// Why [`CoreManager::start`] failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    /// The request's address or token failed validation.
    InvalidRequest(String),
    /// A live core already serves the requested address.
    AlreadyRunning(String),
    /// The core binary disappeared or cannot be read.
    CoreMissing(String),
    /// The on-disk core no longer matches the pinned SHA-256.
    CoreMismatch(String),
    /// Spawning the core or delivering its token failed.
    Spawn(String),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::InvalidRequest(message)
            | StartError::AlreadyRunning(message)
            | StartError::CoreMissing(message)
            | StartError::CoreMismatch(message)
            | StartError::Spawn(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for StartError {}

/// Tracks all running cores and owns their lifecycle.
#[derive(Debug)]
pub struct CoreManager {
    core: CoreInfo,
    sessions: Mutex<HashMap<String, ManagedCore>>,
    diagnostics: Arc<Mutex<VecDeque<String>>>,
}

impl CoreManager {
    /// Creates a manager for `core` with no sessions running.
    pub fn new(core: CoreInfo) -> Self {
        Self {
            core,
            sessions: Mutex::new(HashMap::new()),
            diagnostics: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Static information about the managed core.
    pub fn core_info(&self) -> &CoreInfo {
        &self.core
    }

    /// UID that is allowed to issue requests to the helper.
    pub fn owner_uid(&self) -> u32 {
        self.core.owner_uid
    }

    /// GID paired with [`CoreManager::owner_uid`].
    pub fn owner_gid(&self) -> u32 {
        self.core.owner_gid
    }

    /// SHA-256 reported to the host in `/ping` and `/start` responses.
    pub fn core_sha256(&self) -> &str {
        &self.core.sha256
    }

    /// Canonical path of the managed core binary.
    pub fn core_path(&self) -> &Path {
        &self.core.path
    }

    /// Number of sessions currently tracked (running or not yet pruned).
    pub fn session_count(&self) -> usize {
        self.lock_sessions().len()
    }

    /// A snapshot of the most recent core stderr lines.
    pub fn diagnostics(&self) -> Vec<String> {
        let ring = self.diagnostics.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        ring.iter().cloned().collect()
    }

    /// Starts a core for `address`, delivering `token` on its stdin.
    ///
    /// The token is written to the core's stdin followed by a newline and the
    /// pipe is then closed. The core's stdout is discarded; stderr is forwarded
    /// to the helper's stderr as `[concord] <line>` and kept in a small ring
    /// buffer for diagnostics.
    pub fn start(
        &self,
        address: &str,
        token: &str,
        host_pid: Option<u32>,
    ) -> Result<StartResponse, StartError> {
        validate_address(address, self.core.owner_uid).map_err(StartError::InvalidRequest)?;
        validate_token(token).map_err(StartError::InvalidRequest)?;

        let mut sessions = self.lock_sessions();

        // A previous core for this address may have exited on its own; reap it
        // before deciding the address is still taken.
        if let Some(stale_id) = sessions
            .iter()
            .find(|(_, core)| core.address == address)
            .map(|(id, _)| id.clone())
        {
            let still_running = match sessions.get_mut(&stale_id) {
                Some(core) => !matches!(core.child.try_wait(), Ok(Some(_))),
                None => false,
            };
            if still_running {
                return Err(StartError::AlreadyRunning(format!(
                    "a core is already running for {address}"
                )));
            }
            sessions.remove(&stale_id);
        }

        if !self.core.path.is_file() {
            return Err(StartError::CoreMissing(format!(
                "core binary not found: {}",
                self.core.path.display()
            )));
        }
        if self.core.pinned {
            let actual = sha256_file(&self.core.path).map_err(|error| {
                StartError::CoreMissing(format!(
                    "cannot verify core {}: {error}",
                    self.core.path.display()
                ))
            })?;
            if actual != self.core.sha256 {
                return Err(StartError::CoreMismatch(format!(
                    "core binary changed on disk: expected {}, got {} for {}",
                    self.core.sha256,
                    actual,
                    self.core.path.display()
                )));
            }
        }

        let session_id = loop {
            let candidate = generate_session_id();
            if !sessions.contains_key(&candidate) {
                break candidate;
            }
        };

        let mut command = Command::new(&self.core.path);
        command
            .arg(address)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(dir) = self.core.path.parent() {
            command.current_dir(dir);
        }
        // Give each core its own process group so SIGTERM/SIGKILL can take down
        // the whole tree (a shell wrapper plus anything it spawned).
        command.process_group(0);
        if self.core.euid == 0 && self.core.owner_uid != 0 {
            let uid = self.core.owner_uid;
            let gid = self.core.owner_gid;
            // SAFETY: only async-signal-safe libc calls are made between fork
            // and exec; on failure the error is reported through the pipe.
            unsafe {
                command.pre_exec(move || {
                    if libc::setresgid(gid, 0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::setresuid(uid, 0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }

        // A core binary that is being replaced (for example by an update) can
        // briefly be open for writing, which makes `exec` fail with ETXTBSY.
        // Retry for a short while instead of failing the start.
        const EXEC_BUSY_RETRIES: usize = 20;
        const EXEC_BUSY_BACKOFF: Duration = Duration::from_millis(10);
        let mut child = {
            let mut attempt = 0usize;
            loop {
                match command.spawn() {
                    Ok(child) => break child,
                    Err(error)
                        if attempt < EXEC_BUSY_RETRIES
                            && error.kind() == io::ErrorKind::ExecutableFileBusy =>
                    {
                        attempt += 1;
                        thread::sleep(EXEC_BUSY_BACKOFF);
                    }
                    Err(error) => {
                        return Err(StartError::Spawn(format!(
                            "failed to spawn core {}: {error}",
                            self.core.path.display()
                        )))
                    }
                }
            }
        };
        let pid = child.id();

        // Deliver the session token on stdin, then close the pipe.
        let stdin_result = match child.stdin.take() {
            Some(mut stdin) => stdin
                .write_all(token.as_bytes())
                .and_then(|()| stdin.write_all(b"\n"))
                .and_then(|()| stdin.flush()),
            None => Err(io::Error::new(
                io::ErrorKind::Other,
                "core stdin pipe is unavailable",
            )),
        };
        if let Err(error) = stdin_result {
            terminate_child(&mut child, pid);
            return Err(StartError::Spawn(format!(
                "failed to deliver the session token to core pid {pid}: {error}"
            )));
        }

        if let Some(stderr) = child.stderr.take() {
            let diagnostics = Arc::clone(&self.diagnostics);
            let spawned = thread::Builder::new()
                .name(format!("concord-stderr-{pid}"))
                .spawn(move || {
                    for line in BufReader::new(stderr).lines() {
                        let Ok(line) = line else { break };
                        eprintln!("[concord] {line}");
                        let mut ring = diagnostics
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if ring.len() >= DIAGNOSTIC_LINES {
                            ring.pop_front();
                        }
                        ring.push_back(line);
                    }
                });
            if let Err(error) = spawned {
                terminate_child(&mut child, pid);
                return Err(StartError::Spawn(format!(
                    "failed to start the stderr reader for core pid {pid}: {error}"
                )));
            }
        }

        let managed = ManagedCore {
            session_id: session_id.clone(),
            pid,
            address: address.to_string(),
            host_pid,
            child,
            started_at: Instant::now(),
        };
        sessions.insert(session_id.clone(), managed);
        drop(sessions);
        eprintln!("[flclash-rs-helper] started core session={session_id} pid={pid} address={address}");
        Ok(StartResponse {
            session_id,
            pid,
            core_sha256: self.core.sha256.clone(),
        })
    }

    /// Stops and reaps the core for `session_id`.
    ///
    /// Returns `true` when a live core was terminated and `false` when the
    /// session is unknown or its core had already exited.
    pub fn stop(&self, session_id: &str) -> bool {
        let Some(mut core) = self.take_session(session_id) else {
            return false;
        };
        if matches!(core.child.try_wait(), Ok(Some(_))) {
            return false;
        }
        let stopped = terminate_child(&mut core.child, core.pid);
        eprintln!(
            "[flclash-rs-helper] stopped core session={} pid={} (terminated={stopped})",
            core.session_id, core.pid
        );
        stopped
    }

    /// Stops and reaps every managed core. Returns how many live cores were
    /// terminated.
    ///
    /// All cores receive `SIGTERM` first; ones that do not exit within
    /// [`STOP_GRACE`] are killed. The wait is shared, not per core.
    pub fn stop_all(&self) -> usize {
        let drained: Vec<ManagedCore> = {
            let mut sessions = self.lock_sessions();
            sessions.drain().map(|(_, core)| core).collect()
        };
        if drained.is_empty() {
            return 0;
        }

        let mut pending: Vec<ManagedCore> = Vec::new();
        for mut core in drained {
            if matches!(core.child.try_wait(), Ok(Some(_))) {
                continue;
            }
            signal_process_group(core.pid, libc::SIGTERM);
            pending.push(core);
        }
        if pending.is_empty() {
            return 0;
        }

        let mut stopped = 0usize;
        let deadline = Instant::now() + STOP_GRACE;
        while !pending.is_empty() && Instant::now() < deadline {
            let mut still_running = Vec::new();
            for mut core in pending {
                match core.child.try_wait() {
                    Ok(Some(_)) => stopped += 1,
                    _ => still_running.push(core),
                }
            }
            pending = still_running;
            if !pending.is_empty() {
                thread::sleep(STOP_POLL);
            }
        }
        for mut core in pending {
            signal_process_group(core.pid, libc::SIGKILL);
            let _ = core.child.kill();
            let _ = core.child.wait();
            stopped += 1;
        }
        stopped
    }

    /// Reaps dead sessions: children that exited on their own and cores whose
    /// host process is gone. Returns how many orphaned cores were stopped.
    pub fn prune_dead(&self) -> usize {
        let mut exited: Vec<String> = Vec::new();
        {
            let mut sessions = self.lock_sessions();
            let ids: Vec<String> = sessions.keys().cloned().collect();
            for id in ids {
                let exited_now = match sessions.get_mut(&id) {
                    Some(core) => match core.child.try_wait() {
                        Ok(Some(status)) => Some(status.to_string()),
                        _ => None,
                    },
                    None => None,
                };
                if let Some(status) = exited_now {
                    eprintln!("[flclash-rs-helper] core session={id} exited on its own ({status})");
                    exited.push(id);
                }
            }
            for id in &exited {
                sessions.remove(id);
            }
        }

        let orphaned: Vec<(String, u32)> = {
            let sessions = self.lock_sessions();
            sessions
                .iter()
                .filter_map(|(id, core)| match core.host_pid {
                    Some(pid) if !pid_alive(pid) => Some((id.clone(), pid)),
                    _ => None,
                })
                .collect()
        };
        let mut stopped = 0usize;
        for (id, host_pid) in orphaned {
            eprintln!(
                "[flclash-rs-helper] host process pid={host_pid} is gone; stopping core session={id}"
            );
            if self.stop(&id) {
                stopped += 1;
            }
        }
        stopped
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, ManagedCore>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn take_session(&self, session_id: &str) -> Option<ManagedCore> {
        let mut sessions = self.lock_sessions();
        sessions.remove(session_id)
    }
}

/// Streams `path` through SHA-256 and returns 64 lowercase hex characters.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Generates a session id: 16 random bytes as 32 lowercase hex characters.
pub fn generate_session_id() -> String {
    random_hex_32()
}

/// Generates a session token in the same format as the host's tokens.
pub fn generate_token() -> String {
    random_hex_32()
}

fn random_hex_32() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Returns `true` when a process with `pid` exists (including zombies).
///
/// A process owned by another user still counts as alive (`EPERM`).
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Sends `signal` to the child's process group (which equals its PID because
/// the core was spawned with `process_group(0)`), falling back to the PID.
fn signal_process_group(pid: u32, signal: libc::c_int) {
    if pid == 0 {
        return;
    }
    let target = pid as libc::pid_t;
    let group_result = unsafe { libc::kill(-target, signal) };
    if group_result != 0 {
        unsafe {
            libc::kill(target, signal);
        }
    }
}

/// Terminates a live child: `SIGTERM` to its process group, wait up to
/// [`STOP_GRACE`], then `SIGKILL` the group and reap. Returns `true` when a
/// live process was terminated and `false` when it had already exited.
fn terminate_child(child: &mut Child, pid: u32) -> bool {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return false;
    }
    signal_process_group(pid, libc::SIGTERM);
    let deadline = Instant::now() + STOP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(STOP_POLL);
            }
            Err(_) => break,
        }
    }
    signal_process_group(pid, libc::SIGKILL);
    let _ = child.kill();
    let _ = child.wait();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{validate_session_id, validate_token};
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    fn write_stub(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write stub");
        let mut permissions = std::fs::metadata(&path).expect("stat stub").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).expect("chmod stub");
        path
    }

    fn test_owner() -> (u32, u32, u32) {
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        let euid = unsafe { libc::geteuid() };
        (uid, gid, euid)
    }

    fn manager_for(core: PathBuf, sha: String, pinned: bool) -> CoreManager {
        let (uid, gid, euid) = test_owner();
        CoreManager::new(CoreInfo {
            path: core,
            sha256: sha,
            owner_uid: uid,
            owner_gid: gid,
            euid,
            pinned,
        })
    }

    fn unique_address(tag: &str) -> String {
        let uid = unsafe { libc::getuid() };
        format!(
            "/run/user/{uid}/flclash-rs-core-{tag}-{}-{}.sock",
            std::process::id(),
            generate_session_id()
        )
    }

    fn wait_until(deadline: Duration, mut condition: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + deadline;
        loop {
            if condition() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn sha256_matches_known_vectors() {
        let dir = TempDir::new().expect("tempdir");
        let empty = dir.path().join("empty");
        std::fs::write(&empty, b"").expect("write empty");
        assert_eq!(
            sha256_file(&empty).expect("hash empty"),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let abc = dir.path().join("abc");
        std::fs::write(&abc, b"abc").expect("write abc");
        assert_eq!(
            sha256_file(&abc).expect("hash abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let missing = dir.path().join("missing");
        assert!(sha256_file(&missing).is_err());
    }

    #[test]
    fn session_ids_and_tokens_are_32_lowercase_hex_and_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..16 {
            let session_id = generate_session_id();
            let token = generate_token();
            assert_eq!(session_id.len(), 32);
            assert_eq!(token.len(), 32);
            assert!(session_id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
            assert!(token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
            assert!(validate_session_id(&session_id).is_ok());
            assert!(validate_token(&token).is_ok());
            assert!(seen.insert(session_id));
            assert!(seen.insert(token));
        }
    }

    #[test]
    fn pid_liveness_distinguishes_current_process_from_invalid_pids() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
        assert!(!pid_alive(u32::MAX));
    }

    #[test]
    fn stop_terminates_the_whole_process_group() {
        let dir = TempDir::new().expect("tempdir");
        let child_pid_file = dir.path().join("sleeper.pid");
        let body = format!(
            "#!/bin/sh\nIFS= read -r token\nsleep 30 &\necho $! > '{}'\nwait\n",
            child_pid_file.display()
        );
        let stub = write_stub(dir.path(), "core-group.sh", &body);
        let sha = sha256_file(&stub).expect("hash stub");
        let manager = manager_for(stub, sha, false);
        let address = unique_address("group");
        let token = generate_token();
        let response = manager.start(&address, &token, None).expect("start");
        assert!(wait_until(Duration::from_secs(2), || child_pid_file.exists()));
        let registered = std::fs::read_to_string(&child_pid_file).expect("read pid file");
        let sleeper_pid: u32 = registered.trim().parse().expect("parse sleeper pid");
        assert!(pid_alive(sleeper_pid), "background child should be running");
        assert!(manager.stop(&response.session_id));
        assert!(
            wait_until(Duration::from_secs(2), || !pid_alive(response.pid)),
            "core pid should be gone"
        );
        assert!(
            wait_until(Duration::from_secs(2), || !pid_alive(sleeper_pid)),
            "background child should have been terminated with the process group"
        );
    }

    #[test]
    fn start_stop_lifecycle_and_duplicate_address() {
        let dir = TempDir::new().expect("tempdir");
        let argv_file = dir.path().join("argv.txt");
        let token_file = dir.path().join("token.txt");
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" > '{argv}'\nIFS= read -r token\nprintf '%s\\n' \"$token\" > '{token}'\nexec sleep 30\n",
            argv = argv_file.display(),
            token = token_file.display()
        );
        let stub = write_stub(dir.path(), "core.sh", &body);
        let sha = sha256_file(&stub).expect("hash stub");
        let manager = manager_for(stub, sha.clone(), false);

        let address = unique_address("lifecycle");
        let token = generate_token();
        let first = manager.start(&address, &token, None).expect("start first");
        assert_eq!(first.session_id.len(), 32);
        assert!(validate_session_id(&first.session_id).is_ok());
        assert_eq!(first.core_sha256, sha);
        assert!(first.pid > 0);
        assert!(pid_alive(first.pid));
        assert!(wait_until(Duration::from_secs(2), || argv_file.exists()
            && token_file.exists()));
        assert_eq!(
            std::fs::read_to_string(&argv_file).expect("argv").trim(),
            address
        );
        assert_eq!(
            std::fs::read_to_string(&token_file).expect("token").trim(),
            token
        );

        // Duplicate address while the first core is alive is rejected.
        let duplicate = manager.start(&address, &generate_token(), None);
        assert!(matches!(duplicate, Err(StartError::AlreadyRunning(_))));
        assert_eq!(manager.session_count(), 1);

        // A second, distinct session is allowed.
        let second_address = unique_address("lifecycle-second");
        let second = manager
            .start(&second_address, &generate_token(), None)
            .expect("start second");
        assert_ne!(second.session_id, first.session_id);
        assert_ne!(second.pid, first.pid);
        assert!(pid_alive(second.pid));
        assert_eq!(manager.session_count(), 2);

        // Invalid requests never reach the spawn step.
        assert!(matches!(
            manager.start("/tmp/not-allowed.sock", &generate_token(), None),
            Err(StartError::InvalidRequest(_))
        ));
        assert!(matches!(
            manager.start(&unique_address("bad-token"), "not-a-token", None),
            Err(StartError::InvalidRequest(_))
        ));

        // Stop the second session; it is reaped before `stop` returns.
        assert!(manager.stop(&second.session_id));
        assert!(!pid_alive(second.pid));
        assert!(!manager.stop(&second.session_id));
        assert!(!manager.stop(&"0".repeat(32)));
        assert_eq!(manager.session_count(), 1);

        // Stop the first session; `stopped` reports true once and false after.
        assert!(manager.stop(&first.session_id));
        assert!(!pid_alive(first.pid));
        assert!(!manager.stop(&first.session_id));
        assert_eq!(manager.session_count(), 0);
    }

    #[test]
    fn start_reports_missing_core_and_pinned_mismatch() {
        let dir = TempDir::new().expect("tempdir");
        let missing = dir.path().join("no-such-core");
        let manager = manager_for(missing, "00".repeat(32), true);
        let error = manager
            .start(&unique_address("missing"), &generate_token(), None)
            .expect_err("missing core must fail");
        assert!(matches!(error, StartError::CoreMissing(_)));

        let stub = write_stub(dir.path(), "core.sh", "#!/bin/sh\nexec sleep 30\n");
        let actual = sha256_file(&stub).expect("hash stub");
        // Pinned with a wrong hash: mismatch is reported before spawning.
        let pinned = manager_for(stub.clone(), "00".repeat(32), true);
        let error = pinned
            .start(&unique_address("mismatch"), &generate_token(), None)
            .expect_err("pinned mismatch must fail");
        assert!(matches!(error, StartError::CoreMismatch(_)));
        assert_eq!(pinned.session_count(), 0);

        // Pinned with the right hash starts and reports that hash.
        let good = manager_for(stub.clone(), actual.clone(), true);
        let response = good
            .start(&unique_address("good"), &generate_token(), None)
            .expect("start pinned");
        assert_eq!(response.core_sha256, actual);
        assert!(good.stop(&response.session_id));

        // Unpinned accepts a different hash (the caller computed it at startup).
        let unpinned = manager_for(stub, "11".repeat(32), false);
        let response = unpinned
            .start(&unique_address("unpinned"), &generate_token(), None)
            .expect("start unpinned");
        assert_eq!(response.core_sha256, "11".repeat(32));
        assert!(unpinned.stop(&response.session_id));
    }

    #[test]
    fn stop_all_stops_every_session() {
        let dir = TempDir::new().expect("tempdir");
        let stub = write_stub(dir.path(), "core.sh", "#!/bin/sh\nexec sleep 30\n");
        let sha = sha256_file(&stub).expect("hash stub");
        let manager = manager_for(stub, sha, false);
        let first = manager
            .start(&unique_address("all-1"), &generate_token(), None)
            .expect("start first");
        let second = manager
            .start(&unique_address("all-2"), &generate_token(), None)
            .expect("start second");
        assert_eq!(manager.session_count(), 2);
        assert_eq!(manager.stop_all(), 2);
        assert_eq!(manager.session_count(), 0);
        assert!(!pid_alive(first.pid));
        assert!(!pid_alive(second.pid));
        assert_eq!(manager.stop_all(), 0);
    }

    #[test]
    fn prune_dead_reaps_exited_children_and_host_dead_sessions() {
        let dir = TempDir::new().expect("tempdir");
        // Exits on its own shortly after receiving the token.
        let short_lived = write_stub(
            dir.path(),
            "short.sh",
            "#!/bin/sh\nIFS= read -r token\nsleep 0.2\n",
        );
        let sha = sha256_file(&short_lived).expect("hash short");
        let manager = manager_for(short_lived, sha, false);
        let exited = manager
            .start(&unique_address("short"), &generate_token(), None)
            .expect("start short");
        // Give the child time to exit, then prune and confirm it is gone.
        assert!(wait_until(Duration::from_secs(3), || {
            manager.prune_dead();
            manager.session_count() == 0
        }));
        assert!(!pid_alive(exited.pid));

        // A session whose host PID does not exist is stopped by prune.
        let long_lived = write_stub(dir.path(), "long.sh", "#!/bin/sh\nexec sleep 30\n");
        let sha = sha256_file(&long_lived).expect("hash long");
        let manager = manager_for(long_lived, sha, false);
        // u32::MAX is never a live PID, so this session is immediately orphaned.
        let orphan = manager
            .start(&unique_address("orphan"), &generate_token(), Some(u32::MAX))
            .expect("start orphan");
        assert!(pid_alive(orphan.pid));
        assert_eq!(manager.prune_dead(), 1);
        assert_eq!(manager.session_count(), 0);
        assert!(
            wait_until(Duration::from_secs(2), || !pid_alive(orphan.pid)),
            "orphaned core should be stopped"
        );
    }

    #[test]
    fn diagnostics_ring_captures_core_stderr() {
        let dir = TempDir::new().expect("tempdir");
        let stub = write_stub(
            dir.path(),
            "noisy.sh",
            "#!/bin/sh\nIFS= read -r token\necho 'first diagnostic line' >&2\necho 'second diagnostic line' >&2\nexec sleep 30\n",
        );
        let sha = sha256_file(&stub).expect("hash noisy");
        let manager = manager_for(stub, sha, false);
        let response = manager
            .start(&unique_address("noisy"), &generate_token(), None)
            .expect("start noisy");
        assert!(wait_until(Duration::from_secs(2), || {
            manager.diagnostics().len() >= 2
        }));
        let lines = manager.diagnostics();
        assert!(lines.iter().any(|line| line == "first diagnostic line"));
        assert!(lines.iter().any(|line| line == "second diagnostic line"));
        assert!(manager.stop(&response.session_id));
    }
}
