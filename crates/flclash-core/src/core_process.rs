//! Concord child-process lifecycle: spawn, token hand-off, socket accept,
//! authentication handshake and shutdown.
//!
//! The host is the IPC listener: it binds `paths.socket_path`, launches
//! `concord <socket_path>`, hands the 32-hex-digit session token over the
//! child's stdin (then closes it), accepts the core's dial-back, and answers
//! the handshake with its HMAC proof. See [`crate::ipc`] for the wire format.
//!
//! When the privileged helper service is usable (running, pinned to the same
//! core binary and allowed to manage our listener address), the core is
//! started and stopped through the helper instead of being spawned directly.
//! That lets the helper grant TUN capabilities without running the whole app
//! as root. The wire protocol is identical in both modes: the host still binds
//! the socket, hands over the token and authenticates the core.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use flclash_helper::client::{HelperClient, HelperClientError};
use flclash_helper::protocol::{StartRequest, StopRequest, validate_address};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::process::Command;
use tokio::sync::watch;

use crate::error::CoreError;
use crate::helper::{self, HelperState, HelperStatus};
use crate::ipc::{self, IpcClient};
use crate::paths::{self, Paths};

/// How long to wait for the core to dial the socket after it was spawned.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for the helper to answer `POST /start` (it spawns the core).
const HELPER_START_TIMEOUT: Duration = Duration::from_secs(10);
/// Best-effort stop timeout when startup fails after the helper spawned the core.
const HELPER_FAILURE_STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// Short best-effort stop timeout used from `Drop` (never blocks teardown long).
const HELPER_DROP_STOP_TIMEOUT: Duration = Duration::from_millis(200);
/// Poll interval for detecting that a helper-managed core exited.
const HELPER_EXIT_POLL: Duration = Duration::from_millis(150);
/// Default grace period between SIGTERM and SIGKILL.
pub const DEFAULT_STOP_GRACE: Duration = Duration::from_secs(4);
/// Number of trailing stderr lines kept for diagnostics.
const STDERR_TAIL_LINES: usize = 20;
const STDERR_LINE_LIMIT: usize = 400;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Resolve the `concord` executable to launch.
///
/// Order: `FLCLASH_RS_CORE`, the path recorded on [`Paths`], then the shared
/// discovery helper (bundled next to the executable / FlClash checkout).
pub fn resolve_core_bin(paths: &Paths) -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("FLCLASH_RS_CORE") {
        let candidate = PathBuf::from(explicit);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(candidate) = &paths.core_bin {
        if candidate.is_file() {
            return Some(candidate.clone());
        }
    }
    paths::discover_core_bin()
}

/// Send a signal to a pid, ignoring failures (the process may have exited).
fn signal(pid: u32, sig: i32) {
    if pid == 0 {
        return;
    }
    // SAFETY: `kill` takes a pid and signal number and cannot fault; a stale
    // pid simply yields ESRCH, which is ignored on purpose.
    let _ = unsafe { libc::kill(pid as libc::pid_t, sig) };
}

/// Handle to a core started through the privileged helper: the helper daemon
/// owns the process, so the host asks it to stop the session instead of
/// signalling the (possibly root-owned) child.
#[derive(Clone, Debug)]
struct HelperSession {
    /// Helper daemon socket that owns the core (`POST /stop` target).
    socket: PathBuf,
    /// Session id returned by `POST /start`.
    session_id: String,
}

/// How [`spawn`] should start the core for a given helper status.
#[derive(Debug, PartialEq, Eq)]
enum HelperDecision {
    /// No helper installed: spawn the core directly, silently.
    Direct,
    /// Helper is installed but not usable; log `reason` once and spawn directly.
    DirectWithReason(String),
    /// Delegate the core spawn + shutdown to the privileged helper.
    UseHelper,
}

/// Whether the listener socket satisfies the helper's address policy
/// (`/run/user/<uid>/flclash-rs-core*.sock`).
fn helper_address_allowed(socket_path: &Path) -> Result<(), String> {
    validate_address(&socket_path.to_string_lossy(), helper::current_uid())
}

/// Decide whether this spawn may go through the privileged helper.
///
/// The helper is used only when it is running, pinned to the same core binary
/// and the host listener lives in the owner's runtime directory (the helper
/// rejects any other address, e.g. the `<data_dir>/core.sock` fallback used
/// when `XDG_RUNTIME_DIR` is unset).
fn helper_decision(
    hs: &HelperStatus,
    socket_path: &Path,
    bin_sha256: Option<&str>,
) -> HelperDecision {
    if !hs.can_use() {
        return match hs.state {
            HelperState::NotInstalled => HelperDecision::Direct,
            _ => HelperDecision::DirectWithReason(format!("helper state is {}", hs.state.id())),
        };
    }
    if let Err(reason) = helper_address_allowed(socket_path) {
        return HelperDecision::DirectWithReason(reason);
    }
    match (hs.helper_core_sha256.as_deref(), bin_sha256) {
        (Some(helper_sha), Some(bin_sha)) if helper_sha != bin_sha => {
            return HelperDecision::DirectWithReason(format!(
                "helper is pinned to a different core ({helper_sha})"
            ));
        }
        // The helper reported a pinned core but we could not hash ours: never
        // hand the session token to a helper we cannot prove matches.
        (Some(_), None) => {
            return HelperDecision::DirectWithReason(
                "cannot hash the core binary to verify the helper pin".to_string(),
            );
        }
        _ => {}
    }
    HelperDecision::UseHelper
}

/// Whether `pid` is a live (non-zombie) process according to `/proc`.
///
/// Helper-managed cores cannot be waited on by the host, so the exit watcher
/// and `wait_exit_within` poll this instead of relying on a child reap. A
/// zombie counts as exited even before the helper reaps it.
fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            // `/proc/<pid>/stat` is `pid (comm) state ...`; the comm field may
            // contain spaces and parentheses, so split on the last ')'.
            let state = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next());
            !matches!(state, Some("Z") | Some("X") | Some("x"))
        }
        Err(_) => {
            // No readable /proc entry: fall back to a signal-0 existence probe.
            // SAFETY: `kill(pid, 0)` performs no signal delivery; it only checks
            // whether the pid exists and is signalable.
            let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
            if rc == 0 {
                return true;
            }
            std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
}

/// Poll `/proc/<pid>` until it is gone or `timeout` elapses.
async fn wait_process_gone(pid: u32, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if !process_alive(pid) {
            return true;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return false;
        }
        let step = Duration::from_millis(25).min(deadline - now);
        tokio::time::sleep(step).await;
    }
}

type ExitOutcome = Result<ExitStatus, String>;

/// A spawned and authenticated concord core process.
///
/// The child is reaped by a background wait task; dropping this value sends
/// SIGTERM and removes the socket as a safety net, while [`CoreProcess::terminate`]
/// performs the graceful, bounded shutdown (SIGTERM → wait → SIGKILL).
/// Helper-managed cores are stopped through the helper instead (see
/// [`HelperSession`]).
pub struct CoreProcess {
    pid: u32,
    socket_path: PathBuf,
    client: IpcClient,
    exit_rx: watch::Receiver<Option<ExitOutcome>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    /// Present when the core was started through the privileged helper.
    helper: Option<HelperSession>,
}

impl CoreProcess {
    /// OS process id of the core.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether this core was started through the privileged helper (and is
    /// therefore owned by the helper daemon rather than a direct child).
    pub fn is_helper_managed(&self) -> bool {
        self.helper.is_some()
    }

    /// The Unix socket the host listens on for this session.
    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }

    /// An authenticated IPC client for this core session.
    pub fn client(&self) -> IpcClient {
        self.client.clone()
    }

    /// Last lines the core wrote to stderr (for error diagnostics).
    pub fn stderr_tail(&self) -> Vec<String> {
        lock(&self.stderr_tail).iter().cloned().collect()
    }

    /// The exit outcome if the process already exited.
    pub fn exit_now(&self) -> Option<ExitOutcome> {
        self.exit_rx.borrow().clone()
    }

    /// Wait until the core process exits.
    pub async fn wait_exit(&self) -> Result<ExitStatus, CoreError> {
        let mut rx = self.exit_rx.clone();
        loop {
            if let Some(outcome) = rx.borrow().clone() {
                return outcome.map_err(CoreError::Core);
            }
            if rx.changed().await.is_err() {
                return Err(CoreError::Core(
                    "core exit watcher ended unexpectedly".to_string(),
                ));
            }
        }
    }

    /// Wait up to `timeout` for the process to exit; returns whether it did.
    pub async fn wait_exit_within(&self, timeout: Duration) -> bool {
        if self.helper.is_some() {
            // Helper-managed cores are not our children: poll `/proc` instead of
            // relying on a child reap.
            return wait_process_gone(self.pid, timeout).await;
        }
        tokio::time::timeout(timeout, self.wait_exit())
            .await
            .is_ok()
    }

    /// Close the IPC session and stop the child: SIGTERM, wait `grace`, then
    /// SIGKILL. Removes the socket file. Safe to call more than once.
    ///
    /// In helper mode the child is owned by the helper daemon, so shutdown asks
    /// the helper to stop the session and polls `/proc/<pid>`; the host only
    /// signals the process directly when the helper is unreachable (e.g. the
    /// helper crashed or runs in non-root test mode), ignoring EPERM.
    pub async fn terminate(&self, grace: Duration) {
        self.client.close();
        if let Some(helper) = &self.helper {
            self.terminate_via_helper(helper, grace).await;
            self.remove_socket();
            return;
        }
        if self.exit_now().is_none() {
            signal(self.pid, libc::SIGTERM);
        }
        if !self.wait_exit_within(grace).await {
            signal(self.pid, libc::SIGKILL);
            let _ = self.wait_exit_within(Duration::from_secs(1)).await;
        }
        self.remove_socket();
    }

    async fn terminate_via_helper(&self, helper: &HelperSession, grace: Duration) {
        let pid = self.pid;
        let mut helper_reachable = true;
        if self.exit_now().is_none() {
            // STOP_TIMEOUT = grace + 5s: the helper has its own SIGTERM grace
            // and reaps the core before answering.
            let timeout = grace + Duration::from_secs(5);
            let socket = helper.socket.clone();
            let session_id = helper.session_id.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                HelperClient::new(socket).stop(&StopRequest { session_id }, timeout)
            })
            .await;
            match outcome {
                Ok(Ok(resp)) => {
                    // `stopped == false` means the helper saw no live session
                    // for this id: usually the core already exited when the IPC
                    // connection closed (the desktop core shuts down on EOF), or
                    // the helper lost track of it. Either way the wait below is
                    // authoritative; the `still alive` check reports the latter.
                    let _ = resp;
                }
                Ok(Err(err)) => {
                    eprintln!("[engine] helper stop failed for core pid {pid}: {err}");
                    if matches!(err, HelperClientError::Unavailable(_)) {
                        helper_reachable = false;
                    }
                }
                Err(err) => {
                    eprintln!("[engine] helper stop task failed for core pid {pid}: {err}");
                    helper_reachable = false;
                }
            }
            if !helper_reachable {
                // The helper is unreachable; the host user may still be allowed
                // to signal the core directly (e.g. non-root helper test mode).
                // EPERM is ignored: a root-owned core can only be stopped by the
                // helper (or the kernel when the host exits).
                signal(pid, libc::SIGTERM);
            }
        }
        if !self.wait_exit_within(grace).await {
            if !helper_reachable {
                // Best-effort escalation while the helper is gone. This fails
                // harmlessly when the core runs as root.
                signal(pid, libc::SIGKILL);
                let _ = self.wait_exit_within(Duration::from_secs(1)).await;
            }
            if process_alive(pid) {
                eprintln!("[engine] helper core {pid} still alive after stop");
            }
        }
    }

    fn remove_socket(&self) {
        match std::fs::remove_file(&self.socket_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => eprintln!(
                "[core] could not remove socket {}: {err}",
                self.socket_path.display()
            ),
        }
    }
}

impl Drop for CoreProcess {
    fn drop(&mut self) {
        // Safety net when the engine is torn down without `terminate` (e.g. a
        // panic unwinding through an owner). The wait task still reaps the
        // child once it exits.
        //
        // The socket is intentionally *not* removed here: a stale exit monitor
        // can drop its `Arc<CoreProcess>` while a newer session already listens
        // on the same path (a restarted core reuses `<runtime>/flclash-rs-core-
        // <pid>.sock`), and unlinking it would make the new core's dial-back
        // fail. `terminate` removes the socket on every normal teardown, and
        // the next `spawn` clears a leftover stale socket before binding.
        self.client.close();
        if let Some(helper) = &self.helper {
            // Never block teardown for long: ask the helper to stop the session
            // with a short timeout and let it reap the core.
            if self.exit_now().is_none() && process_alive(self.pid) {
                let _ = HelperClient::new(&helper.socket).stop(
                    &StopRequest {
                        session_id: helper.session_id.clone(),
                    },
                    HELPER_DROP_STOP_TIMEOUT,
                );
            }
            return;
        }
        if self.exit_now().is_none() {
            signal(self.pid, libc::SIGTERM);
        }
    }
}

/// Launch a new core process and complete the IPC handshake.
///
/// Steps: bind the host socket, spawn `concord <socket>`, write the session
/// token to stdin and close it, accept the core's dial-back, prove the token,
/// then keep draining stdout/stderr and reaping the child.
pub async fn spawn(paths: &Paths) -> Result<CoreProcess, CoreError> {
    paths.ensure_dirs()?;
    let bin = resolve_core_bin(paths).ok_or_else(|| {
        CoreError::Core(
            "concord core binary not found; set FLCLASH_RS_CORE or build FlClash/concord"
                .to_string(),
        )
    })?;
    let socket_path = paths.socket_path.clone();
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            CoreError::Core(format!(
                "cannot create socket directory {}: {err}",
                parent.display()
            ))
        })?;
    }
    // A stale socket file from a crashed host would make bind fail.
    if socket_path.exists() {
        match std::fs::remove_file(&socket_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(CoreError::Core(format!(
                    "cannot remove stale socket {}: {err}",
                    socket_path.display()
                )))
            }
        }
    }

    // Decide up front whether the privileged helper should own the core. The
    // decision only inspects helper status, the listener address and the core
    // binary hash, so an absent or unusable helper leaves direct spawning
    // unchanged.
    let helper_status = helper::status();
    let decision = helper_decision(
        &helper_status,
        &socket_path,
        helper::sha256_file_cached(&bin).as_deref(),
    );
    if let HelperDecision::DirectWithReason(reason) = &decision {
        eprintln!("[core] helper not used: {reason}; starting core directly");
    }

    let listener = UnixListener::bind(&socket_path).map_err(|err| {
        CoreError::Core(format!(
            "cannot bind IPC socket {}: {err}",
            socket_path.display()
        ))
    })?;

    let token = ipc::generate_token();
    if decision == HelperDecision::UseHelper {
        // The helper spawns the core and owns it; the rest of the start-up
        // (token hand-off, accept, handshake, exit watching) is identical.
        return spawn_via_helper(socket_path, listener, token).await;
    }

    let mut command = Command::new(&bin);
    command
        .arg(&socket_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);
    let mut child = command.spawn().map_err(|err| {
        let _ = std::fs::remove_file(&socket_path);
        CoreError::Core(format!("failed to launch {}: {err}", bin.display()))
    })?;
    let pid = child.id().unwrap_or(0);
    let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));

    // Drain both pipes right away: a core that writes errors must never block
    // on a full pipe, and the tail explains startup failures.
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            // The core writes diagnostics to stderr; stdout is drained and ignored.
            while let Ok(Some(_line)) = lines.next_line().await {}
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let tail = Arc::clone(&stderr_tail);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = if line.chars().count() > STDERR_LINE_LIMIT {
                    let mut short: String = line.chars().take(STDERR_LINE_LIMIT).collect();
                    short.push('…');
                    short
                } else {
                    line
                };
                eprintln!("[concord] {line}");
                let mut guard = lock(&tail);
                if guard.len() >= STDERR_TAIL_LINES {
                    guard.pop_front();
                }
                guard.push_back(line);
            }
        });
    }

    // Hand the session token over stdin, then close the pipe.
    if let Some(mut stdin) = child.stdin.take() {
        let line = format!("{token}\n");
        let write = async {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await?;
            Ok::<(), std::io::Error>(())
        };
        if let Err(err) = write.await {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(format!(
                "failed to hand the session token to the core: {err}{}",
                stderr_tail_suffix(&stderr_tail)
            )));
        }
        // Dropping stdin closes the pipe.
    }

    // The core dials the socket once it holds the token.
    let accepted = tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept()).await;
    drop(listener);
    let stream = match accepted {
        Ok(Ok((stream, _))) => stream,
        Ok(Err(err)) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(format!(
                "IPC accept failed: {err}{}",
                stderr_tail_suffix(&stderr_tail)
            )));
        }
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(format!(
                "the core did not connect to the IPC socket in time{}",
                stderr_tail_suffix(&stderr_tail)
            )));
        }
    };

    let client = match IpcClient::accept_handshake(stream, &token).await {
        Ok(client) => client,
        Err(err) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(format!(
                "IPC authentication failed: {err}{}",
                stderr_tail_suffix(&stderr_tail)
            )));
        }
    };

    // Reap the child asynchronously so engine code can watch for unexpected exits.
    let (exit_tx, exit_rx) = watch::channel::<Option<ExitOutcome>>(None);
    tokio::spawn(async move {
        let outcome = child.wait().await.map_err(|err| err.to_string());
        let _ = exit_tx.send(Some(outcome));
    });

    Ok(CoreProcess {
        pid,
        socket_path,
        client,
        exit_rx,
        stderr_tail,
        helper: None,
    })
}

/// Helper-managed variant of [`spawn`]: the listener is already bound and the
/// session token generated; ask the privileged helper to start the core, then
/// accept and authenticate its dial-back exactly like the direct path.
async fn spawn_via_helper(
    socket_path: PathBuf,
    listener: UnixListener,
    token: String,
) -> Result<CoreProcess, CoreError> {
    let helper_socket = helper::socket_path();
    let request = StartRequest {
        address: socket_path.to_string_lossy().into_owned(),
        token: token.clone(),
    };
    let start_socket = helper_socket.clone();
    let started = tokio::task::spawn_blocking(move || {
        HelperClient::new(start_socket).start(&request, HELPER_START_TIMEOUT)
    })
    .await;
    let response = match started {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => {
            drop(listener);
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(format!(
                "helper failed to start core: {err}"
            )));
        }
        Err(err) => {
            drop(listener);
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(format!(
                "helper failed to start core: helper start task failed: {err}"
            )));
        }
    };
    let pid = response.pid;
    let session_id = response.session_id.clone();
    eprintln!("[engine] starting core via privileged helper (pid={pid}, session={session_id})");

    // The helper passes `address` + `token` to the core, which dials our
    // pre-bound listener and authenticates with the token.
    let accepted = tokio::time::timeout(ACCEPT_TIMEOUT, listener.accept()).await;
    drop(listener);
    let stream = match accepted {
        Ok(Ok((stream, _))) => stream,
        Ok(Err(err)) => {
            stop_helper_session(&helper_socket, &session_id).await;
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(format!("IPC accept failed: {err}")));
        }
        Err(_) => {
            stop_helper_session(&helper_socket, &session_id).await;
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(
                "the core did not connect to the IPC socket in time".to_string(),
            ));
        }
    };

    let client = match IpcClient::accept_handshake(stream, &token).await {
        Ok(client) => client,
        Err(err) => {
            stop_helper_session(&helper_socket, &session_id).await;
            let _ = std::fs::remove_file(&socket_path);
            return Err(CoreError::Core(format!(
                "IPC authentication failed: {err}"
            )));
        }
    };

    let (exit_tx, exit_rx) = watch::channel::<Option<ExitOutcome>>(None);
    spawn_helper_exit_waiter(pid, exit_tx);

    Ok(CoreProcess {
        pid,
        socket_path,
        client,
        exit_rx,
        // Helper-managed cores run under the helper, so the host never sees
        // their stderr.
        stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
        helper: Some(HelperSession {
            socket: helper_socket,
            session_id,
        }),
    })
}

/// Best-effort `POST /stop` after the helper started a core we could not use
/// (accept/handshake failure), so no orphan process or socket is left behind.
async fn stop_helper_session(helper_socket: &Path, session_id: &str) {
    let socket = helper_socket.to_path_buf();
    let session_id = session_id.to_string();
    let result = tokio::task::spawn_blocking(move || {
        HelperClient::new(socket).stop(&StopRequest { session_id }, HELPER_FAILURE_STOP_TIMEOUT)
    })
    .await;
    match result {
        Ok(Ok(resp)) => {
            if resp.stopped {
                eprintln!(
                    "[engine] helper stopped core session {} after failed startup",
                    resp.session_id
                );
            }
        }
        Ok(Err(err)) => eprintln!("[engine] helper stop after failed startup failed: {err}"),
        Err(err) => eprintln!("[engine] helper stop task failed: {err}"),
    }
}

/// Watch a helper-managed core via `/proc/<pid>` and publish its exit on
/// `exit_tx` so the engine's exit monitor notices unexpected deaths.
fn spawn_helper_exit_waiter(pid: u32, exit_tx: watch::Sender<Option<ExitOutcome>>) {
    let spawned = std::thread::Builder::new()
        .name(format!("concord-exit-{pid}"))
        .spawn(move || {
            loop {
                if !process_alive(pid) {
                    break;
                }
                if exit_tx.receiver_count() == 0 {
                    // The owner is gone (CoreProcess dropped); nothing to report.
                    return;
                }
                std::thread::sleep(HELPER_EXIT_POLL);
            }
            let _ = exit_tx.send(Some(Err(format!("helper-managed core {pid} exited"))));
        });
    if let Err(err) = spawned {
        eprintln!("[core] could not start exit watcher for helper core {pid}: {err}");
    }
}

fn stderr_tail_suffix(tail: &Arc<Mutex<VecDeque<String>>>) -> String {
    let guard = lock(tail);
    if guard.is_empty() {
        return String::new();
    }
    let text: Vec<&str> = guard.iter().rev().take(4).map(String::as_str).collect();
    format!(
        " (core stderr: {})",
        text.into_iter().rev().collect::<Vec<_>>().join(" | ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::{HelperState, HelperStatus};

    #[test]
    fn helper_address_policy_matches_helper_validation() {
        let uid = helper::current_uid();
        let allowed = PathBuf::from(format!("/run/user/{uid}/flclash-rs-core-1234.sock"));
        assert!(
            helper_address_allowed(&allowed).is_ok(),
            "runtime-dir socket must pass the helper address policy"
        );
        // The `<data_dir>/core.sock` fallback (used when XDG_RUNTIME_DIR is
        // unset) is outside `/run/user/<uid>` and must never go to the helper.
        let data_dir_fallback = PathBuf::from("/tmp/flclash-rs-test/core.sock");
        assert!(helper_address_allowed(&data_dir_fallback).is_err());
        if uid != 0 {
            let wrong_user = PathBuf::from("/run/user/0/flclash-rs-core.sock");
            assert!(helper_address_allowed(&wrong_user).is_err());
        }
    }

    fn status_with(state: HelperState, helper_sha: Option<&str>) -> HelperStatus {
        HelperStatus {
            state,
            helper_core_sha256: helper_sha.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn helper_decision_only_uses_ready_helper_with_matching_core_and_address() {
        let uid = helper::current_uid();
        let socket = PathBuf::from(format!("/run/user/{uid}/flclash-rs-core-9.sock"));
        let fallback = PathBuf::from("/tmp/flclash-rs-test/core.sock");

        // Not installed: direct spawn without noise.
        assert_eq!(
            helper_decision(&status_with(HelperState::NotInstalled, None), &socket, None),
            HelperDecision::Direct
        );
        // Installed but not answering: direct spawn, reason logged once.
        assert!(matches!(
            helper_decision(
                &status_with(HelperState::InstalledNotRunning, None),
                &socket,
                None
            ),
            HelperDecision::DirectWithReason(_)
        ));
        assert!(matches!(
            helper_decision(
                &status_with(
                    HelperState::CoreMismatch {
                        helper: "helper-sha".into(),
                        host: "host-sha".into(),
                    },
                    Some("helper-sha"),
                ),
                &socket,
                Some("host-sha"),
            ),
            HelperDecision::DirectWithReason(_)
        ));
        // Running + matching core + runtime-dir socket: delegate.
        assert_eq!(
            helper_decision(
                &status_with(HelperState::Running, Some("abc")),
                &socket,
                Some("abc")
            ),
            HelperDecision::UseHelper
        );
        // Running but pinned to another core: never send the token there.
        assert!(matches!(
            helper_decision(
                &status_with(HelperState::Running, Some("abc")),
                &socket,
                Some("def")
            ),
            HelperDecision::DirectWithReason(_)
        ));
        // Running but the listener fell back to the data dir: the helper would
        // reject the address, so spawn directly instead.
        assert!(matches!(
            helper_decision(
                &status_with(HelperState::Running, Some("abc")),
                &fallback,
                Some("abc")
            ),
            HelperDecision::DirectWithReason(_)
        ));
    }

    #[test]
    fn process_alive_tracks_child_lifetime() {
        assert!(!process_alive(0));
        assert!(process_alive(std::process::id()));

        // A live child counts as alive...
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        assert!(process_alive(pid), "fresh child should be alive");
        let _ = child.kill();
        let _ = child.wait();
        assert!(!process_alive(pid), "reaped child should not be alive");

        // ...and an exited-but-unreaped zombie counts as exited, otherwise the
        // helper-mode exit watcher would never notice an unreaped core.
        let mut zombie_child = std::process::Command::new("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn true");
        let zombie_pid = zombie_child.id();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let stat = std::fs::read_to_string(format!("/proc/{zombie_pid}/stat")).unwrap_or_default();
            let state = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next());
            if state == Some("Z") {
                assert!(
                    !process_alive(zombie_pid),
                    "zombie process must count as exited"
                );
                break;
            }
            if std::time::Instant::now() >= deadline {
                // Platform without a usable /proc: skip the zombie assertion.
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = zombie_child.wait();
        assert!(!process_alive(zombie_pid));
    }
}
