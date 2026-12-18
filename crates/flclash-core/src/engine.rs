//! Engine orchestration facade used by the GUI.
//!
//! Owner: core-ipc (A).
//!
//! `Engine` owns the Concord core subprocess, the JSON-RPC client and the
//! background watchers that keep an [`EngineSnapshot`] in sync with the core.
//! It is `Clone + Send + Sync` and every method returns immediately: work is
//! serialized on a dedicated tokio runtime thread started by [`Engine::new`],
//! and failures become user-facing [`Notice`]s in the snapshot instead of
//! panics.
//!
//! The lifecycle contract lives in `docs/CONTRACTS.md` §4.1; the wire protocol
//! shapes live in `crates/flclash-core/src/ipc.rs` and were verified against a
//! live Concord build.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use futures::FutureExt;
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, oneshot};

use crate::core_process::{self, CoreProcess};
use crate::error::CoreError;
use crate::ipc::{CoreApi, IpcClient, Watch};
use crate::model::*;
use crate::paths::Paths;
use crate::profile;
use crate::store::Store;

/// Maximum number of samples kept in `EngineSnapshot::traffic_history`.
const TRAFFIC_HISTORY_MAX: usize = 180;
/// Maximum number of entries kept in `EngineSnapshot::logs`.
const LOG_MAX: usize = 2000;
/// Maximum number of entries kept in `EngineSnapshot::dns_entries`.
const DNS_MAX: usize = 1000;
/// Maximum number of pending notices kept in `EngineSnapshot::notices`.
const NOTICE_MAX: usize = 500;
/// Maximum number of delay records kept per proxy.
const DELAY_HISTORY_MAX: usize = 10;
/// How often proxy states are refreshed while an engine is running.
const PERIODIC_REFRESH: Duration = Duration::from_secs(2);
/// Delay between closing and reopening a watch stream after a resync/end.
const WATCH_REOPEN_DELAY: Duration = Duration::from_millis(150);
/// Delay before retrying a watch that failed to open.
const WATCH_RETRY_DELAY: Duration = Duration::from_millis(400);
/// Upper bound for how long one watch open may block session startup.
const WATCH_OPEN_TIMEOUT: Duration = Duration::from_secs(3);
/// Total time `start_session` may spend opening the initial watch set.
const WATCH_OPEN_BUDGET: Duration = Duration::from_secs(8);
/// Timeout for reopening a watch stream from the background retry loop.
const WATCH_REOPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for snapshot reads.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(5);
/// URLs tried by the outbound exit-IP probe, in preference order.
const OUTBOUND_IP_URLS: [&str; 3] = [
    "https://www.cloudflare.com/cdn-cgi/trace",
    "https://api.ip.sb/geoip",
    "https://ipinfo.io/json",
];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_lock<T>(m: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_lock<T>(m: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Commands + shared state
// ---------------------------------------------------------------------------

/// A unit of work serialized on the engine worker.
enum Command {
    Connect {
        ack: Option<oneshot::Sender<()>>,
    },
    Disconnect {
        ack: Option<oneshot::Sender<()>>,
    },
    ApplyProfile {
        profile_id: i64,
        start: bool,
    },
    Reapply,
    StartEngine,
    StopEngine,
    SetMode {
        mode: CoreMode,
    },
    SelectProxy {
        group: String,
        proxy: String,
    },
    TestDelays {
        proxies: Vec<String>,
        url: Option<String>,
        timeout_ms: Option<u64>,
    },
    CloseConnections {
        ids: Vec<u64>,
    },
    ClearDnsCache,
    FlushFakeIp,
    ResetTraffic,
    ProbeOutboundIp {
        proxy: Option<String>,
    },
    UpdateGeo {
        kind: String,
    },
    RefreshStates,
    Rpc {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value, CoreError>>,
    },
    Shutdown {
        done: Option<std::sync::mpsc::Sender<()>>,
    },
}

struct RuntimeHandles {
    handle: tokio::runtime::Handle,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// State shared between the public `Engine` handle, the worker and the
/// background watchers.
struct Shared {
    paths: Paths,
    store: Arc<Store>,
    snapshot: Mutex<EngineSnapshot>,
    /// Optional synthetic snapshot returned by `snapshot()` (`--screenshot`
    /// and `--demo` fixtures).
    snapshot_override: RwLock<Option<EngineSnapshot>>,
    commands: mpsc::UnboundedSender<Command>,
    runtime: Arc<Mutex<Option<RuntimeHandles>>>,
    /// Set once shutdown/disconnect has torn the session down, so the exit
    /// monitor does not report an expected stop as an error.
    closing: AtomicBool,
    shutdown_done: AtomicBool,
    /// Incremented on every new session; the exit monitor only reports for the
    /// session generation that is still current.
    session_gen: AtomicU64,
    /// Most recently spawned core process, so shutdown can force it down even
    /// if the worker is blocked in a long RPC.
    session_core: Mutex<Option<Arc<CoreProcess>>>,
    notice_seq: AtomicU64,
    /// Demo/screenshot mode: while set, commands are dropped and RPCs fail
    /// without spawning a core session, so synthetic fixtures never touch a
    /// real core process.
    passive: AtomicBool,
}

impl Shared {
    fn snapshot_clone(&self) -> EngineSnapshot {
        lock(&self.snapshot).clone()
    }

    fn mutate(&self, f: impl FnOnce(&mut EngineSnapshot)) {
        let mut guard = lock(&self.snapshot);
        f(&mut guard);
    }

    fn notice(&self, level: NoticeLevel, text: impl Into<String>) {
        let text = text.into();
        let now = now_millis();
        // Collapse identical back-to-back notices (e.g. the same engine fault
        // reported by both a refresh and a watch) so toasts don't stack.
        {
            let guard = lock(&self.snapshot);
            if let Some(last) = guard.notices.back() {
                if last.level == level && last.text == text && now.saturating_sub(last.time) < 3000
                {
                    return;
                }
            }
        }
        let seq = self.notice_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let notice = Notice {
            seq,
            time: now,
            level,
            text,
        };
        let mut guard = lock(&self.snapshot);
        guard.notices.push_back(notice);
        while guard.notices.len() > NOTICE_MAX {
            guard.notices.pop_front();
        }
    }

    /// Stop the worker, wait for it to finish, then join the runtime thread.
    /// Safe to call from any thread and idempotent.
    fn shutdown(&self) {
        if self.shutdown_done.swap(true, Ordering::SeqCst) {
            return;
        }
        self.closing.store(true, Ordering::SeqCst);
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let sent = self
            .commands
            .send(Command::Shutdown {
                done: Some(done_tx),
            })
            .is_ok();
        if sent && done_rx.recv_timeout(Duration::from_secs(10)).is_err() {
            // The worker is stuck in a long call. Tear the core down so the
            // call fails quickly and the worker can observe the shutdown.
            let core = lock(&self.session_core).take();
            let handle = lock(&self.runtime).as_ref().map(|r| r.handle.clone());
            if let (Some(core), Some(handle)) = (core, handle) {
                let _ = handle.block_on(core.terminate(Duration::from_secs(2)));
            }
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        }
        let thread = lock(&self.runtime).take().and_then(|mut r| r.thread.take());
        if let Some(thread) = thread {
            let _ = thread.join();
        }
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        lock(&self.session_core).take();
        let mut guard = lock(&self.snapshot);
        guard.connected = false;
        guard.applying = false;
        guard.core_running = false;
        guard.core_via_helper = false;
        guard.outbound_probing = false;
        guard.outbound_probe_error = None;
        guard.testing.clear();
        guard.engine = EngineStatus::default();
    }
}

/// Calls [`Shared::shutdown`] when the last `Engine` clone is dropped.
struct HandleGuard {
    shared: Arc<Shared>,
}

impl Drop for HandleGuard {
    fn drop(&mut self) {
        self.shared.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Public facade
// ---------------------------------------------------------------------------

/// Handle to the Concord core and its watchers. Cheap to clone.
#[derive(Clone)]
pub struct Engine {
    shared: Arc<Shared>,
    _guard: Arc<HandleGuard>,
}

impl Engine {
    /// Create an engine and start its runtime thread. The worker starts on the
    /// dedicated thread so callers never block; no core process is spawned
    /// until [`Engine::connect`] (or a command that needs a core) runs.
    pub fn new(paths: Paths, store: Arc<Store>) -> Self {
        let (commands, command_rx) = mpsc::unbounded_channel();
        let runtime_slot: Arc<Mutex<Option<RuntimeHandles>>> = Arc::new(Mutex::new(None));
        let shared = Arc::new(Shared {
            paths: paths.clone(),
            store: Arc::clone(&store),
            snapshot: Mutex::new(EngineSnapshot::default()),
            snapshot_override: RwLock::new(None),
            commands,
            runtime: Arc::clone(&runtime_slot),
            closing: AtomicBool::new(false),
            shutdown_done: AtomicBool::new(false),
            session_gen: AtomicU64::new(0),
            session_core: Mutex::new(None),
            notice_seq: AtomicU64::new(0),
            passive: AtomicBool::new(false),
        });

        match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("flclash-engine")
            .build()
        {
            Ok(rt) => {
                let handle = rt.handle().clone();
                let worker_shared = Arc::clone(&shared);
                let worker_paths = paths.clone();
                let worker_store = Arc::clone(&store);
                let spawned = std::thread::Builder::new()
                    .name("flclash-engine-rt".to_string())
                    .spawn(move || {
                        rt.block_on(async move {
                            worker_loop(worker_shared, command_rx, worker_paths, worker_store)
                                .await;
                        });
                    });
                match spawned {
                    Ok(thread) => {
                        *lock(&runtime_slot) = Some(RuntimeHandles {
                            handle,
                            thread: Some(thread),
                        });
                    }
                    Err(err) => {
                        eprintln!("[engine] failed to spawn runtime thread: {err}");
                    }
                }
            }
            Err(err) => {
                eprintln!("[engine] failed to build tokio runtime: {err}");
            }
        }

        let guard = Arc::new(HandleGuard {
            shared: Arc::clone(&shared),
        });
        Engine {
            shared,
            _guard: guard,
        }
    }

    pub fn paths(&self) -> &Paths {
        &self.shared.paths
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.shared.store
    }

    /// Current snapshot. When a synthetic snapshot override is installed
    /// (screenshot/demo fixtures), that is returned instead of live state.
    pub fn snapshot(&self) -> Arc<EngineSnapshot> {
        if let Some(over) = read_lock(&self.shared.snapshot_override).clone() {
            return Arc::new(over);
        }
        Arc::new(self.shared.snapshot_clone())
    }

    /// Install (or clear) a synthetic snapshot used by `--screenshot`/`--demo`
    /// fixtures. While set, [`Engine::snapshot`] returns a clone of it.
    pub fn set_snapshot_override(&self, snapshot: Option<EngineSnapshot>) {
        *write_lock(&self.shared.snapshot_override) = snapshot;
    }

    /// Apply a mutation to the live snapshot without going through a core
    /// round trip. Used by the shell for optimistic UI state.
    pub fn inject_snapshot(&self, f: impl FnOnce(&mut EngineSnapshot)) {
        self.shared.mutate(f);
    }

    /// Put the engine into passive (demo/screenshot) mode. While passive, all
    /// commands are dropped and `api()` RPCs fail immediately, so a synthetic
    /// fixture never spawns or talks to a real core process.
    pub fn set_passive(&self, passive: bool) {
        self.shared.passive.store(passive, Ordering::SeqCst);
    }

    pub fn is_passive(&self) -> bool {
        self.shared.passive.load(Ordering::SeqCst)
    }

    /// `CoreApi` backed by this engine's connection. RPCs issued before
    /// `connect()` auto-connect on the worker first; failures surface as clean
    /// [`CoreError`]s.
    pub fn api(&self) -> Arc<dyn CoreApi> {
        Arc::new(EngineApi {
            engine: self.clone(),
        })
    }

    fn send(&self, command: Command) {
        if self.shared.passive.load(Ordering::SeqCst) {
            return;
        }
        if self.shared.commands.send(command).is_err()
            && !self.shared.shutdown_done.load(Ordering::SeqCst)
        {
            eprintln!("[engine] worker is not running; command dropped");
        }
    }

    /// Ensure a core session exists. Idempotent and non-blocking.
    pub fn connect(&self) {
        self.send(Command::Connect { ack: None });
    }

    /// Tear the session down and stop the core process. Idempotent.
    pub fn disconnect(&self) {
        self.send(Command::Disconnect { ack: None });
    }

    /// Apply a stored profile and optionally start the engine.
    pub fn apply_profile(&self, profile_id: i64, start: bool) {
        self.send(Command::ApplyProfile { profile_id, start });
    }

    /// Re-apply the current profile with freshly loaded settings.
    pub fn reapply(&self) {
        self.send(Command::Reapply);
    }

    pub fn start_engine(&self) {
        self.send(Command::StartEngine);
    }

    pub fn stop_engine(&self) {
        self.send(Command::StopEngine);
    }

    pub fn set_mode(&self, mode: CoreMode) {
        self.send(Command::SetMode { mode });
    }

    pub fn select_proxy(&self, group: &str, proxy: &str) {
        self.send(Command::SelectProxy {
            group: group.to_string(),
            proxy: proxy.to_string(),
        });
    }

    pub fn test_delay(&self, proxy: &str, url: Option<String>, timeout_ms: Option<u64>) {
        self.send(Command::TestDelays {
            proxies: vec![proxy.to_string()],
            url,
            timeout_ms,
        });
    }

    pub fn test_delays(&self, proxies: Vec<String>, url: Option<String>, timeout_ms: Option<u64>) {
        self.send(Command::TestDelays {
            proxies,
            url,
            timeout_ms,
        });
    }

    pub fn close_connection(&self, id: u64) {
        self.send(Command::CloseConnections { ids: vec![id] });
    }

    pub fn close_all_connections(&self) {
        self.send(Command::CloseConnections { ids: Vec::new() });
    }

    pub fn clear_dns_cache(&self) {
        self.send(Command::ClearDnsCache);
    }

    pub fn flush_fake_ip(&self) {
        self.send(Command::FlushFakeIp);
    }

    pub fn reset_traffic(&self) {
        self.send(Command::ResetTraffic);
    }

    pub fn probe_outbound_ip(&self, proxy: Option<String>) {
        self.send(Command::ProbeOutboundIp { proxy });
    }

    pub fn update_geo(&self, kind: &str) {
        self.send(Command::UpdateGeo {
            kind: kind.to_string(),
        });
    }

    pub fn refresh_states(&self) {
        self.send(Command::RefreshStates);
    }

    /// Stop the engine, terminate the core and join the runtime thread.
    /// Idempotent; also runs when the last `Engine` clone is dropped.
    pub fn shutdown(&self) {
        self.shared.shutdown();
    }
}

struct EngineApi {
    engine: Engine,
}

#[async_trait::async_trait]
impl CoreApi for EngineApi {
    async fn rpc(&self, method: &str, params: Value) -> Result<Value, CoreError> {
        if self.engine.shared.passive.load(Ordering::SeqCst) {
            return Err(CoreError::ipc("demo mode: core is not connected"));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        self.engine
            .shared
            .commands
            .send(Command::Rpc {
                method: method.to_string(),
                params,
                reply: reply_tx,
            })
            .map_err(|_| CoreError::ipc("engine worker is not running"))?;
        match reply_rx.await {
            Ok(result) => result,
            Err(_) => Err(CoreError::ipc("engine worker stopped before replying")),
        }
    }
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

/// Commands that apply a profile or start the engine; while one of these runs
/// the snapshot reports `applying`, which the GUI renders as "connecting".
fn marks_applying(command: &Command) -> bool {
    matches!(
        command,
        Command::Connect { .. }
            | Command::StartEngine
            | Command::ApplyProfile { .. }
            | Command::Reapply
    )
}

async fn worker_loop(
    shared: Arc<Shared>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    paths: Paths,
    store: Arc<Store>,
) {
    let mut worker = Worker {
        shared: Arc::clone(&shared),
        paths,
        store,
        session: None,
        last_profile: None,
    };
    // The proxies page lists the selected profile's groups and nodes while
    // the engine is stopped; load that preview once up front so the first
    // frame after launch already has it.
    worker.refresh_profile_preview();
    while let Some(command) = commands.recv().await {
        match command {
            Command::Shutdown { done } => {
                let outcome = std::panic::AssertUnwindSafe(worker.shutdown_session())
                    .catch_unwind()
                    .await;
                if outcome.is_err() {
                    eprintln!("[engine] worker panicked during shutdown");
                }
                if let Some(tx) = done {
                    let _ = tx.send(());
                }
                break;
            }
            other => {
                // An apply/start in flight is what the UI renders as
                // "connecting"; a session that merely exists (from a probe or
                // a mode patch) must not keep that state forever.
                let applying = marks_applying(&other);
                if applying {
                    shared.mutate(|s| s.applying = true);
                }
                let outcome = std::panic::AssertUnwindSafe(worker.handle(other))
                    .catch_unwind()
                    .await;
                if applying {
                    shared.mutate(|s| s.applying = false);
                }
                if outcome.is_err() {
                    eprintln!("[engine] worker recovered from an internal panic");
                    shared.notice(NoticeLevel::Error, "引擎内部错误（已恢复）".to_string());
                }
            }
        }
    }
    // Never leave a core running when the worker exits.
    let leftover = worker.session.take();
    if let Some(session) = leftover {
        session.client.close();
        session.core.terminate(Duration::from_secs(3)).await;
    }
    *lock(&shared.session_core) = None;
}

struct Session {
    core: Arc<CoreProcess>,
    client: IpcClient,
}

struct Worker {
    shared: Arc<Shared>,
    paths: Paths,
    store: Arc<Store>,
    session: Option<Session>,
    /// Profile most recently applied in this worker's lifetime.
    last_profile: Option<i64>,
}

impl Worker {
    fn report(&self, context: &str, err: &CoreError) {
        eprintln!("[engine] {context}: {err}");
        self.shared
            .notice(NoticeLevel::Error, format!("{context}: {err}"));
    }

    fn engine_is_running(&self) -> bool {
        lock(&self.shared.snapshot).engine.state == EngineState::Running
    }

    /// The IPC client of a live session, if there is one. This never spawns:
    /// passive commands (state refresh, local resets, cache flushes, ...) must
    /// work off an existing core instead of starting an unconfigured one —
    /// spawning without an applied config was the "stuck connecting" bug class
    /// (Round 11/12).
    fn live_session(&self) -> Option<IpcClient> {
        self.session
            .as_ref()
            .filter(|s| !s.client.is_closed() && s.core.exit_now().is_none())
            .map(|s| s.client.clone())
    }

    /// Whether the core has a configuration applied (or is running). Mode
    /// patches, proxy selection and delay tests only make sense then: spawning
    /// a session for them without a config left `connected == true` with an
    /// `Initialized` engine, which the UI rendered as a permanent "connecting".
    fn config_applied(&self) -> bool {
        let snap = lock(&self.shared.snapshot);
        snap.general
            .as_ref()
            .map(|g| g.port != 0 || g.mixed_port != 0)
            .unwrap_or(false)
            || matches!(
                snap.engine.state,
                EngineState::Configured | EngineState::Running
            )
    }

    /// Refresh the stopped-state proxy preview: parse the current profile's
    /// `proxies`/`proxy-groups` and publish them as `snapshot.proxy_groups`
    /// (with the persisted selections as `now`). The proxies page polls
    /// `refresh_states`, so opening it while the engine is stopped lists the
    /// profile's groups/nodes and lets the user pick one; the selection is
    /// persisted by `cmd_select` and handed to `config.apply` on connect.
    fn refresh_profile_preview(&self) {
        let settings = match self.store.load_settings() {
            Ok(settings) => settings,
            Err(err) => {
                eprintln!("[engine] profile preview failed: {err}");
                self.shared.mutate(|s| s.proxy_groups = ProxyGroups::default());
                return;
            }
        };
        let Some(profile_id) = settings.current_profile_id.or(self.last_profile) else {
            self.shared.mutate(|s| s.proxy_groups = ProxyGroups::default());
            return;
        };
        let parsed = self
            .store
            .get_profile(profile_id)
            .map_err(|err| err.to_string())
            .and_then(|profile| {
                let profile = profile.ok_or_else(|| "profile not found".to_string())?;
                let yaml = std::fs::read_to_string(self.paths.profile_file(profile_id))
                    .map_err(|err| err.to_string())?;
                profile::preview_proxy_groups(&yaml, &profile.selected_map)
                    .map_err(|err| err.to_string())
            });
        match parsed {
            Ok(groups) => self.shared.mutate(|s| s.proxy_groups = groups),
            Err(err) => {
                eprintln!("[engine] profile preview failed: {err}");
                self.shared.mutate(|s| s.proxy_groups = ProxyGroups::default());
            }
        }
    }

    /// Report an apply/start failure and surface it as `Failed` in the
    /// snapshot. Without this a failed apply leaves `connected == true` with
    /// `Created`/`Initialized`, which the UI renders as a stuck "connecting".
    fn fail_apply(&self, context: &str, err: &CoreError) -> bool {
        self.report(context, err);
        self.mark_apply_failed();
        false
    }

    /// Surface a failed apply/start in the snapshot; a running engine is never
    /// downgraded (e.g. when the core already reported `Running`).
    fn mark_apply_failed(&self) {
        self.shared.mutate(|s| {
            if s.engine.state != EngineState::Running {
                s.engine.state = EngineState::Failed;
            }
        });
    }

    fn bump_profile_rev(&self) {
        self.shared.mutate(|s| {
            s.profile_rev = s.profile_rev.wrapping_add(1);
        });
    }

    async fn handle(&mut self, command: Command) {
        match command {
            Command::Connect { ack } => {
                self.cmd_connect().await;
                if let Some(tx) = ack {
                    let _ = tx.send(());
                }
            }
            Command::Rpc {
                method,
                params,
                reply,
            } => {
                let result = self.cmd_rpc(&method, params).await;
                let _ = reply.send(result);
            }
            Command::Disconnect { ack } => {
                self.cmd_disconnect().await;
                if let Some(tx) = ack {
                    let _ = tx.send(());
                }
            }
            Command::ApplyProfile { profile_id, start } => {
                let _ = self.apply_inner(profile_id, start).await;
            }
            Command::Reapply => self.cmd_reapply().await,
            Command::StartEngine => self.cmd_start().await,
            Command::StopEngine => self.cmd_stop().await,
            Command::SetMode { mode } => self.cmd_set_mode(mode).await,
            Command::SelectProxy { group, proxy } => self.cmd_select(&group, &proxy).await,
            Command::TestDelays {
                proxies,
                url,
                timeout_ms,
            } => self.cmd_test_delays(proxies, url, timeout_ms).await,
            Command::CloseConnections { ids } => self.cmd_close_connections(ids).await,
            Command::ClearDnsCache => {
                self.cmd_simple("dns.clearCache", json!({}), "清除 DNS 缓存失败")
                    .await;
            }
            Command::FlushFakeIp => {
                self.cmd_simple("dns.flushFakeIp", json!({}), "刷新 Fake-IP 失败")
                    .await;
            }
            Command::ResetTraffic => self.cmd_reset_traffic().await,
            Command::ProbeOutboundIp { proxy } => self.cmd_probe_outbound(proxy).await,
            Command::UpdateGeo { kind } => self.cmd_update_geo(&kind).await,
            Command::RefreshStates => self.cmd_refresh_states().await,
            Command::Shutdown { .. } => {}
        }
    }

    // -- session lifecycle --------------------------------------------------

    /// Return a live client, starting a session first when none is connected.
    async fn ensure_session(&mut self) -> Result<IpcClient, CoreError> {
        if let Some(client) = self.live_session() {
            return Ok(client);
        }
        if let Some(session) = self.session.take() {
            // Clean up the dead/closed session before starting a new one.
            session.client.close();
            session.core.terminate(Duration::from_secs(2)).await;
        }
        *lock(&self.shared.session_core) = None;
        self.start_session().await
    }

    async fn start_session(&mut self) -> Result<IpcClient, CoreError> {
        let started = std::time::Instant::now();
        let mut last = started;
        self.shared.closing.store(false, Ordering::SeqCst);
        let gen = self.shared.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *lock(&self.shared.session_core) = None;
        self.shared.mutate(|s| {
            s.core_running = false;
            s.core_via_helper = false;
            s.connected = false;
            s.core = None;
            s.engine = EngineStatus::default();
            s.general = None;
            s.traffic = Traffic::default();
            s.traffic_history.clear();
            s.proxy_groups = ProxyGroups::default();
            s.proxy_states.clear();
            s.connections.clear();
            s.conn_stats = ConnectionStats::default();
            s.logs.clear();
            s.dns_entries.clear();
            s.warnings.clear();
            s.outbound_ip = None;
            s.outbound_probing = false;
            s.outbound_probe_error = None;
            s.testing.clear();
            s.last_seen = None;
        });

        let core = match core_process::spawn(&self.paths).await {
            Ok(core) => Arc::new(core),
            Err(err) => {
                self.shared.mutate(|s| {
                    s.core_running = false;
                    s.core_via_helper = false;
                    s.connected = false;
                });
                return Err(err);
            }
        };
        let via_helper = core.is_helper_managed();
        let spawn_ms = last.elapsed().as_millis();
        last = std::time::Instant::now();
        *lock(&self.shared.session_core) = Some(Arc::clone(&core));
        self.shared.mutate(|s| {
            s.core_running = true;
            s.core_via_helper = via_helper;
            s.connected = false;
        });
        let client = core.client();

        // `core.hello` must be the first request after the handshake.
        let hello_result = match client
            .call_timeout("core.hello", hello_params(), Duration::from_secs(15))
            .await
        {
            Ok(value) => value,
            Err(err) => {
                self.abort_start(&core, &client).await;
                return Err(err);
            }
        };
        let hello_ms = last.elapsed().as_millis();
        last = std::time::Instant::now();

        // `core.init` points the core at our home directory (config, geo data,
        // caches all live under it).
        let init_params = json!({
            "home": self.paths.home_dir.to_string_lossy(),
            "sdkInt": 34,
        });
        if let Err(err) = client
            .call_timeout("core.init", init_params, Duration::from_secs(45))
            .await
        {
            self.abort_start(&core, &client).await;
            return Err(err);
        }
        let init_ms = last.elapsed().as_millis();
        last = std::time::Instant::now();

        let hello = core_hello_from_value(&hello_result);
        self.shared.mutate(|s| {
            s.core = Some(hello);
            s.core_running = true;
            s.core_via_helper = via_helper;
            s.connected = true;
            s.last_seen = Some(now_millis());
        });
        self.session = Some(Session {
            core: Arc::clone(&core),
            client: client.clone(),
        });
        self.spawn_exit_monitor(Arc::clone(&core), client.clone(), gen);
        self.spawn_periodic_refresh(client.clone());
        self.open_watches(&client).await;
        let watches_ms = last.elapsed().as_millis();
        last = std::time::Instant::now();
        refresh_all(&self.shared, &client).await;
        eprintln!(
            "[engine] session ready in {}ms (spawn {spawn_ms}ms, hello {hello_ms}ms, init {init_ms}ms, watches {watches_ms}ms, refresh {}ms)",
            started.elapsed().as_millis(),
            last.elapsed().as_millis()
        );
        Ok(client)
    }

    async fn abort_start(&self, core: &Arc<CoreProcess>, client: &IpcClient) {
        self.shared.mutate(|s| {
            s.core_running = false;
            s.core_via_helper = false;
            s.connected = false;
        });
        client.close();
        core.terminate(Duration::from_secs(2)).await;
        *lock(&self.shared.session_core) = None;
    }

    fn spawn_exit_monitor(&self, core: Arc<CoreProcess>, client: IpcClient, gen: u64) {
        let shared = Arc::clone(&self.shared);
        tokio::spawn(async move {
            client.wait_closed().await;
            let _ = core.wait_exit_within(Duration::from_secs(1)).await;
            if shared.session_gen.load(Ordering::SeqCst) != gen {
                // A newer session (or an intentional disconnect) owns the state.
                return;
            }
            shared.mutate(|s| {
                s.connected = false;
                s.core_running = false;
                s.core_via_helper = false;
                s.outbound_probing = false;
                s.outbound_probe_error = None;
                s.engine = EngineStatus::default();
                s.testing.clear();
            });
            if !shared.closing.load(Ordering::SeqCst) {
                shared.notice(
                    NoticeLevel::Error,
                    format!("核心进程已退出{}", exit_hint(&core)),
                );
            }
            eprintln!("[engine] core session {gen} closed");
        });
    }

    /// Refresh `proxy.states` every ~2s while an engine is running (the core
    /// does not push delay-history updates on its own).
    fn spawn_periodic_refresh(&self, client: IpcClient) {
        let shared = Arc::clone(&self.shared);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(PERIODIC_REFRESH).await;
                if client.is_closed() {
                    break;
                }
                let running = lock(&shared.snapshot).engine.state == EngineState::Running;
                if !running {
                    continue;
                }
                if let Ok(value) = client
                    .call_timeout("proxy.states", json!({}), REFRESH_TIMEOUT)
                    .await
                {
                    apply_proxy_states(&shared, &value);
                }
                shared.mutate(|s| {
                    s.last_seen = Some(now_millis());
                });
            }
        });
    }

    async fn open_watches(&self, client: &IpcClient) {
        let shared = Arc::clone(&self.shared);
        let deadline = tokio::time::Instant::now() + WATCH_OPEN_BUDGET;
        let watches: [(WatchKind, &'static str, Value); 7] = [
            (WatchKind::EngineState, "engine.state", json!({})),
            (
                WatchKind::Events,
                "events.watch",
                json!({ "delays": false, "state": true }),
            ),
            (
                WatchKind::Traffic,
                "traffic.watch",
                json!({ "intervalMs": 1000 }),
            ),
            (WatchKind::Proxy, "proxy.watch", json!({})),
            (WatchKind::Connection, "connection.watch", json!({})),
            (WatchKind::Log, "log.watch", json!({ "level": "debug" })),
            (WatchKind::Dns, "dns.watch", json!({})),
        ];
        for (kind, method, params) in watches {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                eprintln!(
                    "[engine] skipping watch open of {method}: open budget exhausted; retrying in the background"
                );
                tokio::spawn(run_watch(
                    Arc::clone(&shared),
                    client.clone(),
                    kind,
                    method,
                    params,
                    None,
                ));
                continue;
            }
            let timeout = WATCH_OPEN_TIMEOUT.min(deadline.saturating_duration_since(now));
            spawn_open_watch(
                Arc::clone(&shared),
                client.clone(),
                kind,
                method,
                params,
                timeout,
            )
            .await;
        }
    }

    async fn cmd_connect(&mut self) {
        if let Err(err) = self.ensure_session().await {
            self.report("连接核心失败", &err);
            self.mark_apply_failed();
        }
    }

    async fn cmd_disconnect(&mut self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.session_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(session) = self.session.take() {
            session.client.close();
            session.core.terminate(Duration::from_secs(3)).await;
        }
        *lock(&self.shared.session_core) = None;
        self.shared.mutate(|s| {
            s.connected = false;
            s.core_running = false;
            s.core_via_helper = false;
            s.engine = EngineStatus::default();
            s.general = None;
            s.proxy_groups = ProxyGroups::default();
            s.proxy_states.clear();
            s.connections.clear();
            s.conn_stats = ConnectionStats::default();
            s.traffic = Traffic::default();
            s.traffic_history.clear();
            s.outbound_ip = None;
            s.outbound_probing = false;
            s.outbound_probe_error = None;
            s.warnings.clear();
            s.testing.clear();
        });
    }

    /// Stop the engine, disconnect and terminate the core. Used by `shutdown`.
    async fn shutdown_session(&mut self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.session_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(session) = self.session.as_ref() {
            if !session.client.is_closed() {
                let _ = tokio::time::timeout(
                    Duration::from_secs(3),
                    session
                        .client
                        .call_timeout("engine.stop", json!({}), Duration::from_secs(2)),
                )
                .await;
            }
        }
        if let Some(session) = self.session.take() {
            session.client.close();
            session.core.terminate(Duration::from_secs(3)).await;
        }
        *lock(&self.shared.session_core) = None;
        self.shared.mutate(|s| {
            s.connected = false;
            s.core_running = false;
            s.core_via_helper = false;
            s.outbound_probing = false;
            s.outbound_probe_error = None;
            s.testing.clear();
            // The core is gone: reset the engine status so observers see a
            // clean stopped state instead of a stale `Running`.
            s.engine = EngineStatus::default();
        });
    }

    // -- configuration ------------------------------------------------------

    async fn cmd_rpc(&mut self, method: &str, params: Value) -> Result<Value, CoreError> {
        let client = match self.ensure_session().await {
            Ok(client) => client,
            Err(err) => {
                self.report("连接核心失败", &err);
                return Err(err);
            }
        };
        client.call(method, params).await
    }

    /// Build the config for `profile_id` from the stored settings and profile
    /// YAML, write it to `paths.config_path`, apply it, then optionally start.
    /// Returns `true` when the config was applied.
    async fn apply_inner(&mut self, profile_id: i64, start: bool) -> bool {
        let started = std::time::Instant::now();
        eprintln!("[engine] applying profile {profile_id} (start={start})");
        let client = match self.ensure_session().await {
            Ok(client) => client,
            Err(err) => {
                return self.fail_apply("连接核心失败", &err);
            }
        };

        let settings = match self.store.load_settings() {
            Ok(settings) => settings,
            Err(err) => {
                return self.fail_apply("读取设置失败", &err);
            }
        };
        let profile = match self.store.get_profile(profile_id) {
            Ok(Some(profile)) => profile,
            Ok(None) => {
                return self.fail_apply(
                    "应用配置失败",
                    &CoreError::NotFound(format!("profile {profile_id}")),
                );
            }
            Err(err) => {
                return self.fail_apply("读取配置失败", &err);
            }
        };
        let yaml = match std::fs::read_to_string(self.paths.profile_file(profile_id)) {
            Ok(yaml) => yaml,
            Err(err) => {
                return self.fail_apply("读取配置失败", &CoreError::Io(err));
            }
        };
        let content = match profile::build_config(&settings, &yaml) {
            Ok(content) => content,
            Err(err) => {
                return self.fail_apply("构建配置失败", &err);
            }
        };
        if !settings.dns_override {
            for entry in profile::ignored_dns_upstreams(&yaml) {
                self.shared.notice(
                    NoticeLevel::Warning,
                    format!(
                        "已忽略已停服的 DNS 上游 {entry}（DNS.SB 已停止服务，域名解析到回环地址）"
                    ),
                );
            }
        }
        if let Err(err) = profile::write_config(&self.paths, &content) {
            return self.fail_apply("写入配置失败", &err);
        }

        let was_running = self.engine_is_running();
        // Apply in `Working` mode: omit `profile` so the core reads our merged
        // `home/config.yaml` whole. Passing `profile.path` would route through
        // `ProfileSource::Merged`, which keeps only proxies/groups/rules from
        // the named file and silently drops rule-providers, dns, tun, ports,
        // mode and every other overlay section (root-caused by core-data).
        let apply_params = json!({
            "selection": profile.selected_map,
        });
        match client
            .call_timeout("config.apply", apply_params, Duration::from_secs(45))
            .await
        {
            Ok(value) => {
                let warnings = warnings_from_value(&value);
                self.shared.mutate(|s| {
                    s.warnings = warnings;
                });
            }
            Err(err) => {
                // Keep the snapshot honest about the state the core ended up in.
                refresh_all(&self.shared, &client).await;
                return self.fail_apply("应用配置失败", &err);
            }
        }

        self.last_profile = Some(profile_id);
        if settings.current_profile_id != Some(profile_id) {
            let mut next = settings.clone();
            next.current_profile_id = Some(profile_id);
            match self.store.save_settings(&next) {
                Ok(()) => self.bump_profile_rev(),
                Err(err) => eprintln!("[engine] persist current profile failed: {err}"),
            }
        }

        // Find out whether the apply left the engine running, then start it if
        // the caller asked for it (or it was running before the apply).
        self.refresh_engine_state(&client).await;
        let running_after_apply = self.engine_is_running();
        let want_start = start || was_running;
        let mut start_error = None;
        if want_start && !running_after_apply {
            match client
                .call_timeout("engine.start", json!({}), Duration::from_secs(60))
                .await
            {
                Ok(_) => {}
                Err(err) => start_error = Some(err),
            }
        }
        self.refresh_engine_state(&client).await;
        refresh_all(&self.shared, &client).await;
        if let Some(err) = start_error {
            self.fail_apply("启动引擎失败", &err);
        }
        if self.engine_is_running() {
            let _ = self.refresh_proxy_states(&client).await;
            if settings.dashboard_exit_address {
                self.cmd_probe_outbound(None).await;
            }
        }
        eprintln!(
            "[engine] apply finished in {}ms (profile {profile_id}, running={})",
            started.elapsed().as_millis(),
            self.engine_is_running()
        );
        true
    }

    async fn cmd_reapply(&mut self) {
        let settings = match self.store.load_settings() {
            Ok(settings) => settings,
            Err(err) => {
                self.report("读取设置失败", &err);
                return;
            }
        };
        let Some(profile_id) = self.last_profile.or(settings.current_profile_id) else {
            // Nothing applied yet: reapply is a no-op without a current profile.
            return;
        };
        let was_running = self.engine_is_running();
        let _ = self.apply_inner(profile_id, was_running).await;
    }

    async fn cmd_start(&mut self) {
        let client = match self.ensure_session().await {
            Ok(client) => client,
            Err(err) => {
                self.report("连接核心失败", &err);
                self.mark_apply_failed();
                return;
            }
        };
        match client
            .call_timeout("engine.start", json!({}), Duration::from_secs(60))
            .await
        {
            Ok(_) => {
                self.refresh_engine_state(&client).await;
                refresh_all(&self.shared, &client).await;
                if self.engine_is_running() {
                    let _ = self.refresh_proxy_states(&client).await;
                }
            }
            Err(err) => {
                self.report("启动引擎失败", &err);
                self.refresh_engine_state(&client).await;
                self.mark_apply_failed();
            }
        }
    }

    async fn cmd_stop(&mut self) {
        let Some(client) = self.live_session() else {
            // Nothing is running: there is no core to stop, and stopping must
            // never spawn one just to have a session.
            self.reset_probe_state();
            return;
        };
        match client
            .call_timeout("engine.stop", json!({}), Duration::from_secs(30))
            .await
        {
            Ok(_) => {
                self.refresh_engine_state(&client).await;
            }
            Err(err) => {
                self.report("停止引擎失败", &err);
                self.refresh_engine_state(&client).await;
            }
        }
        // A stopped engine cannot be probing: drop any stale probe flags so
        // the exit-IP panel does not carry an old result into a stopped state.
        self.reset_probe_state();
    }

    async fn cmd_set_mode(&mut self, mode: CoreMode) {
        // Persist first so the setting survives even when the core is not
        // configured yet and cannot take a patch.
        match self.store.load_settings() {
            Ok(mut settings) => {
                if settings.mode != mode {
                    settings.mode = mode;
                    if let Err(err) = self.store.save_settings(&settings) {
                        self.report("保存设置失败", &err);
                    }
                }
            }
            Err(err) => self.report("读取设置失败", &err),
        }
        // Optimistically reflect the new mode in the snapshot.
        self.shared.mutate(|s| match s.general.as_mut() {
            Some(general) => general.mode = mode,
            None => {
                s.general = Some(GeneralState {
                    mode,
                    ..Default::default()
                });
            }
        });

        if !self.config_applied() {
            // `config.patch` requires an applied config, and spawning a core
            // just to have the patch rejected would leave a connected
            // unconfigured session behind (the UI looked stuck in
            // "connecting"). The next `config.apply` picks the persisted mode
            // up from the settings.
            return;
        }
        let client = match self.ensure_session().await {
            Ok(client) => client,
            Err(err) => {
                self.report("连接核心失败", &err);
                return;
            }
        };
        match client
            .call_timeout(
                "config.patch",
                json!({ "mode": mode.as_str() }),
                Duration::from_secs(15),
            )
            .await
        {
            Ok(value) => {
                let seq = value.get("seq").and_then(Value::as_u64).unwrap_or(0);
                self.shared.mutate(|s| {
                    if let Some(general) = s.general.as_mut() {
                        general.mode = mode;
                        if seq > 0 {
                            general.seq = seq;
                        }
                    }
                });
                self.refresh_general(&client).await;
            }
            Err(err) => {
                self.report("切换模式失败", &err);
                self.refresh_general(&client).await;
            }
        }
    }

    async fn cmd_select(&mut self, group: &str, proxy: &str) {
        if group.is_empty() {
            return;
        }
        // Optimistic update: the page reacts immediately; the core confirms
        // with a `stateChanged` event and we reconcile on errors.
        self.shared.mutate(|s| {
            if let Some(general) = s.general.as_mut() {
                if proxy.is_empty() {
                    general.selections.remove(group);
                } else {
                    general
                        .selections
                        .insert(group.to_string(), proxy.to_string());
                }
            }
            if let Some(info) = s.proxy_groups.groups.iter_mut().find(|g| g.name == group) {
                info.now = if proxy.is_empty() {
                    None
                } else {
                    Some(proxy.to_string())
                };
            }
        });

        // Persist the selection into the current profile's `selected_map`.
        let profile_id = self.last_profile.or_else(|| {
            self.store
                .load_settings()
                .ok()
                .and_then(|s| s.current_profile_id)
        });
        if let Some(id) = profile_id {
            let group_name = group.to_string();
            let proxy_name = proxy.to_string();
            match self.store.update_profile(id, |profile| {
                if proxy_name.is_empty() {
                    profile.selected_map.remove(&group_name);
                } else {
                    profile
                        .selected_map
                        .insert(group_name.clone(), proxy_name.clone());
                }
            }) {
                Ok(Some(_)) => self.bump_profile_rev(),
                Ok(None) => {}
                Err(err) => eprintln!("[engine] persist selection failed: {err}"),
            }
        }

        if !self.config_applied() {
            // No applied config: the choice is remembered in the profile and
            // the next `config.apply` pushes it to the core. Spawning a
            // session here would leave an unconfigured connected engine that
            // the UI renders as a permanent "connecting".
            return;
        }
        let client = match self.ensure_session().await {
            Ok(client) => client,
            Err(err) => {
                self.report("连接核心失败", &err);
                return;
            }
        };
        match client
            .call_timeout(
                "proxy.select",
                json!({ "group": group, "proxy": proxy }),
                Duration::from_secs(15),
            )
            .await
        {
            Ok(value) => {
                if let Some(seq) = value.get("seq").and_then(Value::as_u64) {
                    if seq > 0 {
                        self.shared.mutate(|s| {
                            if let Some(general) = s.general.as_mut() {
                                general.seq = seq;
                            }
                        });
                    }
                }
                if self.engine_is_running() {
                    let _ = self.refresh_proxy_states(&client).await;
                    let probe = self
                        .store
                        .load_settings()
                        .map(|s| s.dashboard_exit_address)
                        .unwrap_or(false);
                    if probe {
                        self.cmd_probe_outbound(None).await;
                    }
                }
            }
            Err(err) => {
                self.report("切换节点失败", &err);
                refresh_all(&self.shared, &client).await;
            }
        }
    }

    // -- delay tests --------------------------------------------------------

    async fn cmd_test_delays(
        &mut self,
        proxies: Vec<String>,
        url: Option<String>,
        timeout_ms: Option<u64>,
    ) {
        let settings = match self.store.load_settings() {
            Ok(settings) => settings,
            Err(err) => {
                self.report("读取设置失败", &err);
                return;
            }
        };
        let mut names = proxies;
        if names.is_empty() {
            let snap = lock(&self.shared.snapshot);
            names = snap
                .proxy_groups
                .nodes
                .iter()
                .map(|n| n.name.clone())
                .collect();
            if names.is_empty() {
                names = snap.proxy_states.keys().cloned().collect();
            }
        }
        if names.is_empty() {
            return;
        }
        if !self.config_applied() {
            // Delay tests need the core's proxy set; without an applied config
            // there is nothing to test, and spawning a session just for this
            // left the UI in an endless "connecting".
            self.shared
                .notice(NoticeLevel::Warning, "请先连接后再测试延迟".to_string());
            return;
        }
        let client = match self.ensure_session().await {
            Ok(client) => client,
            Err(err) => {
                self.report("连接核心失败", &err);
                return;
            }
        };

        let delay_url = url.filter(|u| !u.is_empty()).or_else(|| {
            if settings.delay_test_url.is_empty() {
                None
            } else {
                Some(settings.delay_test_url.clone())
            }
        });
        let timeout = timeout_ms
            .filter(|t| *t > 0)
            .or(Some(settings.delay_test_timeout_ms.max(1000)));

        {
            let mut snap = lock(&self.shared.snapshot);
            for name in &names {
                snap.testing.insert(name.clone());
            }
        }

        let mut params = Map::new();
        params.insert("proxies".into(), json!(names));
        if let Some(url) = &delay_url {
            params.insert("url".into(), json!(url));
        }
        if let Some(timeout) = timeout {
            params.insert("timeout".into(), json!(timeout));
        }
        let mut watch = match client.open_watch("delay.run", Value::Object(params)).await {
            Ok(watch) => watch,
            Err(err) => {
                self.clear_testing(&names);
                self.report("延迟测试失败", &err);
                return;
            }
        };

        let per_proxy = timeout.unwrap_or(5000);
        let overall = Duration::from_millis(
            per_proxy
                .saturating_mul(2)
                .saturating_add(15_000)
                .clamp(20_000, 120_000),
        );
        let deadline = tokio::time::Instant::now() + overall;
        let mut done = false;
        let mut timed_out = false;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                timed_out = true;
                break;
            }
            match tokio::time::timeout(remaining, watch.next()).await {
                Ok(Some(event)) => {
                    if event.resync {
                        done = true;
                        break;
                    }
                    for item in &event.data {
                        match item.get("type").and_then(Value::as_str).unwrap_or("") {
                            "result" => {
                                let name = item.get("name").and_then(Value::as_str).unwrap_or("");
                                if let Some(value) = item.get("value").and_then(Value::as_i64) {
                                    merge_delay_result(&self.shared, name, value as i32);
                                }
                            }
                            "done" => done = true,
                            _ => {}
                        }
                    }
                    if done {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    timed_out = true;
                    break;
                }
            }
        }
        watch.cancel();
        drop(watch);
        self.clear_testing(&names);

        if timed_out {
            self.report("延迟测试失败", &CoreError::other("延迟测试超时"));
        } else if !done && client.is_closed() {
            self.report("延迟测试失败", &CoreError::ipc("核心连接已关闭"));
        }
        let _ = self.refresh_proxy_states(&client).await;
        self.shared.mutate(|s| {
            s.last_seen = Some(now_millis());
        });
    }

    fn clear_testing(&self, names: &[String]) {
        let mut snap = lock(&self.shared.snapshot);
        for name in names {
            snap.testing.remove(name);
        }
    }

    // -- connections / traffic / dns ---------------------------------------

    async fn cmd_close_connections(&mut self, ids: Vec<u64>) {
        let Some(client) = self.live_session() else {
            // Nothing is connected: drop the local rows only instead of
            // spawning a core just to close them.
            self.shared.mutate(|s| {
                if ids.is_empty() {
                    s.connections.clear();
                } else {
                    s.connections.retain(|c| !ids.contains(&c.id));
                }
                update_conn_stats_locked(s);
            });
            return;
        };
        let (params, ids_for_snapshot) = if ids.is_empty() {
            (json!({ "all": true }), Vec::new())
        } else {
            (json!({ "ids": ids, "all": false }), ids)
        };
        match client
            .call_timeout("connection.close", params, Duration::from_secs(10))
            .await
        {
            Ok(_) => {
                self.shared.mutate(|s| {
                    if ids_for_snapshot.is_empty() {
                        s.connections.clear();
                    } else {
                        s.connections.retain(|c| !ids_for_snapshot.contains(&c.id));
                    }
                    update_conn_stats_locked(s);
                });
            }
            Err(err) => self.report("关闭连接失败", &err),
        }
    }

    async fn cmd_reset_traffic(&mut self) {
        let client = if self.engine_is_running() {
            self.live_session()
        } else {
            None
        };
        let Some(client) = client else {
            // No running engine: the counters are local, so clearing them
            // needs no core (and must not spawn one).
            self.shared.mutate(|s| {
                s.traffic = Traffic::default();
                s.traffic_history.clear();
            });
            return;
        };
        match client
            .call_timeout("traffic.reset", json!({}), Duration::from_secs(10))
            .await
        {
            Ok(_) => {
                self.shared.mutate(|s| {
                    s.traffic = Traffic::default();
                    s.traffic_history.clear();
                });
            }
            Err(err) => self.report("重置流量统计失败", &err),
        }
    }

    async fn cmd_probe_outbound(&mut self, proxy: Option<String>) {
        // Report the probe as in-flight before any potentially slow step
        // (connecting the core, the RPC itself) so observers can show a
        // spinner and drop any stale failure from a previous attempt.
        self.shared.mutate(|s| {
            s.outbound_probing = true;
            s.outbound_probe_error = None;
        });
        // The exit IP can only be probed while the engine is running; without
        // one this must not spawn a core just to have the probe fail.
        let client = if self.engine_is_running() {
            self.live_session()
        } else {
            None
        };
        let Some(client) = client else {
            let message = "核心未运行，请先连接".to_string();
            self.shared.mutate(|s| {
                s.outbound_ip = None;
                s.outbound_probing = false;
                s.outbound_probe_error = Some(message.clone());
            });
            self.report("检测出口 IP 失败", &CoreError::other(message));
            return;
        };
        // Re-arm the probe flags before issuing the request.
        self.shared.mutate(|s| {
            s.outbound_probing = true;
            s.outbound_probe_error = None;
        });
        let params = json!({
            "proxy": proxy.unwrap_or_default(),
            "urls": OUTBOUND_IP_URLS,
            "timeout": 6000,
        });
        match client
            .call_timeout("probe.outboundIp", params, Duration::from_secs(30))
            .await
        {
            Ok(value) => {
                let error = value
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let body = value.get("body").and_then(Value::as_str).unwrap_or("");
                let url = value
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let info = if error.is_empty() {
                    parse_outbound_ip_body(&url, body).map(|ip| OutboundIpInfo {
                        ip,
                        url: url.clone(),
                        delay_ms: value.get("delay").and_then(Value::as_i64).unwrap_or(0),
                        chains: string_list(&value, "chains"),
                    })
                } else {
                    None
                };
                if let Some(info) = info {
                    self.shared.mutate(|s| {
                        s.outbound_ip = Some(info);
                        s.outbound_probing = false;
                        s.outbound_probe_error = None;
                    });
                } else {
                    let reason = if !error.is_empty() {
                        error.to_string()
                    } else if !body.is_empty() {
                        "无法解析出口 IP 响应".to_string()
                    } else {
                        "探测服务无响应".to_string()
                    };
                    self.shared.mutate(|s| {
                        s.outbound_ip = None;
                        s.outbound_probing = false;
                        s.outbound_probe_error = Some(reason);
                    });
                }
            }
            Err(err) => {
                eprintln!("[engine] outbound ip probe failed: {err}");
                // When the RPC fails because the session itself went away
                // (core exit / shutdown), the teardown path reports that; do
                // not leave a stale "probe failed" reason behind for a dead
                // session (this also makes the core-exit race deterministic).
                let session_alive = !client.is_closed();
                self.shared.mutate(|s| {
                    s.outbound_ip = None;
                    s.outbound_probing = false;
                    s.outbound_probe_error = if session_alive {
                        Some(err.to_string())
                    } else {
                        None
                    };
                });
            }
        }
    }

    /// Drop the in-flight/failed exit-IP probe flags. Called whenever the
    /// engine stops or the session ends so a stale spinner or failure never
    /// survives a lifecycle transition.
    fn reset_probe_state(&self) {
        self.shared.mutate(|s| {
            s.outbound_probing = false;
            s.outbound_probe_error = None;
        });
    }

    async fn cmd_update_geo(&mut self, kind: &str) {
        let client = match self.ensure_session().await {
            Ok(client) => client,
            Err(err) => {
                self.report("连接核心失败", &err);
                return;
            }
        };
        let name = kind.trim().to_ascii_uppercase();
        if !matches!(name.as_str(), "MMDB" | "ASN" | "GEOSITE") {
            self.report(
                "更新地理数据失败",
                &CoreError::other(format!("未知的地理数据类型: {name}")),
            );
            return;
        }
        match client
            .call_timeout(
                "geo.update",
                json!({ "type": name.clone() }),
                Duration::from_secs(15),
            )
            .await
        {
            Ok(_) => {
                self.shared
                    .notice(NoticeLevel::Info, format!("开始更新地理数据 {name}…"));
            }
            Err(err) => self.report("更新地理数据失败", &err),
        }
    }

    async fn cmd_simple(&mut self, method: &str, params: Value, context: &str) {
        // Auxiliary actions (clearing the DNS cache, flushing fake-IP) only
        // make sense against a live core; never spawn one just to answer them.
        let Some(client) = self.live_session() else {
            self.shared
                .notice(NoticeLevel::Warning, "请先连接后再操作".to_string());
            return;
        };
        if let Err(err) = client
            .call_timeout(method, params, Duration::from_secs(15))
            .await
        {
            self.report(context, &err);
        }
    }

    async fn cmd_refresh_states(&mut self) {
        // Passive UI poll (the proxies page refreshes every 2 s while visible,
        // and the dashboard refresh button calls it too). It must never spawn a
        // core: without a running engine there is nothing to refresh, and the
        // session spawned just to answer this poll used to leave the proxies
        // page spinning on "正在连接核心…" forever (Round 12). While stopped it
        // refreshes the local profile preview instead, so the proxies page can
        // list the profile's groups and nodes before the engine starts.
        if !self.engine_is_running() {
            self.refresh_profile_preview();
            return;
        }
        let Some(client) = self.live_session() else {
            return;
        };
        if let Err(err) = self.refresh_proxy_states(&client).await {
            self.report("刷新节点状态失败", &err);
        }
    }

    async fn refresh_proxy_states(&self, client: &IpcClient) -> Result<(), CoreError> {
        let value = client
            .call_timeout("proxy.states", json!({}), REFRESH_TIMEOUT)
            .await?;
        apply_proxy_states(&self.shared, &value);
        Ok(())
    }

    async fn refresh_engine_state(&self, client: &IpcClient) {
        if let Ok(value) = client
            .call_timeout("engine.state", json!({}), REFRESH_TIMEOUT)
            .await
        {
            if let Some(status) = parse_engine_status(&value) {
                apply_engine_status(&self.shared, status);
            }
        }
    }

    async fn refresh_general(&self, client: &IpcClient) {
        if let Ok(value) = client
            .call_timeout("config.general", json!({}), REFRESH_TIMEOUT)
            .await
        {
            let prev = lock(&self.shared.snapshot).general.clone();
            if let Some(general) = parse_general(&value, 0, prev.as_ref()) {
                self.shared.mutate(|s| {
                    s.general = Some(general);
                });
            }
        }
    }
}

fn exit_hint(core: &CoreProcess) -> String {
    use std::os::unix::process::ExitStatusExt;
    let mut hint = String::new();
    match core.exit_now() {
        Some(Ok(status)) => {
            if let Some(code) = status.code() {
                hint.push_str(&format!(" (退出码 {code})"));
            }
            if let Some(signal) = status.signal() {
                hint.push_str(&format!(" (信号 {signal})"));
            }
        }
        Some(Err(err)) => hint.push_str(&format!(" ({err})")),
        None => {}
    }
    if let Some(last) = core.stderr_tail().last() {
        let last = last.trim();
        if !last.is_empty() {
            hint.push_str(&format!(": {last}"));
        }
    }
    hint
}

// ---------------------------------------------------------------------------
// Watch tasks
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchKind {
    EngineState,
    Events,
    Traffic,
    Proxy,
    Connection,
    Log,
    Dns,
}

impl WatchKind {
    fn name(self) -> &'static str {
        match self {
            WatchKind::EngineState => "engine.state",
            WatchKind::Events => "events",
            WatchKind::Traffic => "traffic",
            WatchKind::Proxy => "proxy",
            WatchKind::Connection => "connection",
            WatchKind::Log => "log",
            WatchKind::Dns => "dns",
        }
    }
}

/// Open a watch stream and keep draining it on a background task. The initial
/// snapshot is applied synchronously so tests and the GUI see state promptly.
async fn spawn_open_watch(
    shared: Arc<Shared>,
    client: IpcClient,
    kind: WatchKind,
    method: &'static str,
    params: Value,
    timeout: Duration,
) {
    match client
        .open_watch_timeout(method, params.clone(), timeout)
        .await
    {
        Ok(watch) => {
            apply_watch_snapshot(&shared, kind, &watch.snapshot);
            tokio::spawn(run_watch(shared, client, kind, method, params, Some(watch)));
        }
        Err(err) => {
            if !client.is_closed() {
                eprintln!("[engine] open watch {method} failed: {err}");
                tokio::spawn(run_watch(shared, client, kind, method, params, None));
            }
        }
    }
}

async fn run_watch(
    shared: Arc<Shared>,
    client: IpcClient,
    kind: WatchKind,
    method: &'static str,
    params: Value,
    mut current: Option<Watch>,
) {
    let mut logged_open_failure = false;
    loop {
        let mut watch = match current.take() {
            Some(watch) => watch,
            None => {
                if client.is_closed() {
                    break;
                }
                match client
                    .open_watch_timeout(method, params.clone(), WATCH_REOPEN_TIMEOUT)
                    .await
                {
                    Ok(watch) => {
                        logged_open_failure = false;
                        apply_watch_snapshot(&shared, kind, &watch.snapshot);
                        watch
                    }
                    Err(err) => {
                        if client.is_closed() {
                            break;
                        }
                        if !logged_open_failure {
                            eprintln!("[engine] open watch {method} failed: {err}");
                            logged_open_failure = true;
                        }
                        tokio::time::sleep(WATCH_RETRY_DELAY).await;
                        continue;
                    }
                }
            }
        };

        if client.is_closed() {
            break;
        }
        let mut resync = false;
        while let Some(event) = watch.next().await {
            if event.resync {
                resync = true;
                break;
            }
            handle_watch_event(&shared, &client, kind, event).await;
        }
        if client.is_closed() {
            break;
        }
        // The stream ended (server-side resync or close). Reopen shortly; the
        // open reply carries a fresh snapshot for the stateful streams.
        if resync && kind == WatchKind::Events {
            refresh_all(&shared, &client).await;
        }
        tokio::time::sleep(if resync {
            WATCH_REOPEN_DELAY
        } else {
            WATCH_REOPEN_DELAY
        })
        .await;
    }
}

async fn handle_watch_event(
    shared: &Arc<Shared>,
    client: &IpcClient,
    kind: WatchKind,
    event: crate::ipc::WatchEvent,
) {
    if event.dropped > 0 {
        match kind {
            WatchKind::Events | WatchKind::Proxy => {
                // A delta/event was lost; refetch the authoritative snapshots.
                refresh_all(shared, client).await;
            }
            _ => {}
        }
    }
    for item in &event.data {
        match kind {
            WatchKind::EngineState => {
                if let Some(status) = parse_engine_status(item) {
                    apply_engine_status(shared, status);
                }
            }
            WatchKind::Traffic => apply_traffic_sample(shared, item),
            WatchKind::Proxy => apply_proxy_delta(shared, item),
            WatchKind::Connection => apply_connection_delta(shared, item),
            WatchKind::Log => {
                if let Some(entry) = parse_log_entry(item) {
                    let mut snap = lock(&shared.snapshot);
                    snap.logs.push_back(entry);
                    while snap.logs.len() > LOG_MAX {
                        snap.logs.pop_front();
                    }
                    snap.last_seen = Some(now_millis());
                }
            }
            WatchKind::Dns => {
                if let Some(entry) = parse_dns_entry(item) {
                    let mut snap = lock(&shared.snapshot);
                    snap.dns_entries.push_back(entry);
                    while snap.dns_entries.len() > DNS_MAX {
                        snap.dns_entries.pop_front();
                    }
                    snap.last_seen = Some(now_millis());
                }
            }
            WatchKind::Events => handle_core_event(shared, client, item).await,
        }
    }
    let _ = kind.name();
}

fn apply_watch_snapshot(shared: &Shared, kind: WatchKind, snapshot: &Value) {
    match kind {
        WatchKind::EngineState => {
            if let Some(status) = parse_engine_status(snapshot) {
                apply_engine_status(shared, status);
            }
        }
        WatchKind::Traffic => apply_traffic_sample(shared, snapshot),
        WatchKind::Proxy => {
            if snapshot.get("groups").is_some() || snapshot.get("order").is_some() {
                apply_proxy_groups_snapshot(shared, snapshot);
            }
        }
        WatchKind::Connection => {
            if snapshot.get("connections").is_some() {
                apply_connection_delta(shared, snapshot);
            }
        }
        WatchKind::Events | WatchKind::Log | WatchKind::Dns => {}
    }
    shared.mutate(|s| {
        s.last_seen = Some(now_millis());
    });
}

// ---------------------------------------------------------------------------
// Event / snapshot mapping
// ---------------------------------------------------------------------------

async fn handle_core_event(shared: &Arc<Shared>, client: &IpcClient, item: &Value) {
    let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "stateChanged" => {
            let seq = item.get("seq").and_then(Value::as_u64).unwrap_or(0);
            let Some(change) = item.get("change") else {
                return;
            };
            match change.get("type").and_then(Value::as_str).unwrap_or("") {
                "selected" => {
                    let group = change
                        .get("group")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let proxy = change
                        .get("proxy")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if group.is_empty() {
                        return;
                    }
                    shared.mutate(|s| {
                        if let Some(general) = s.general.as_mut() {
                            if seq > 0 {
                                general.seq = seq;
                            }
                            if proxy.is_empty() {
                                general.selections.remove(&group);
                            } else {
                                general.selections.insert(group.clone(), proxy.clone());
                            }
                        }
                        if let Some(info) =
                            s.proxy_groups.groups.iter_mut().find(|g| g.name == group)
                        {
                            info.now = if proxy.is_empty() {
                                None
                            } else {
                                Some(proxy.clone())
                            };
                        }
                    });
                }
                "general" => {
                    let prev = lock(&shared.snapshot).general.clone();
                    if let Some(general) = parse_general(change, seq, prev.as_ref()) {
                        shared.mutate(|s| {
                            s.general = Some(general);
                        });
                    }
                }
                "applied" => {
                    refresh_all(shared, client).await;
                }
                _ => {}
            }
        }
        "delay" => {
            let name = item.get("name").and_then(Value::as_str).unwrap_or("");
            if let Some(value) = item.get("value").and_then(Value::as_i64) {
                merge_delay_result(shared, name, value as i32);
            }
        }
        "resourceUpdate" => {
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
            let name = item.get("name").and_then(Value::as_str).unwrap_or("");
            let phase = item.get("phase").and_then(Value::as_str).unwrap_or("");
            let error = item.get("error").and_then(Value::as_str).unwrap_or("");
            if kind == "geo" {
                match phase {
                    "updated" | "unchanged" => {
                        shared.notice(NoticeLevel::Success, format!("地理数据 {name} 更新完成"))
                    }
                    "failed" => shared.notice(
                        NoticeLevel::Error,
                        format!(
                            "地理数据 {name} 更新失败{}",
                            if error.is_empty() {
                                String::new()
                            } else {
                                format!(": {error}")
                            }
                        ),
                    ),
                    _ => {}
                }
            } else if phase == "failed" && !error.is_empty() && error != "superseded" {
                eprintln!("[engine] resource {kind} {name} failed: {error}");
            }
        }
        _ => {}
    }
}

async fn refresh_all(shared: &Arc<Shared>, client: &IpcClient) {
    if let Ok(value) = client
        .call_timeout("config.general", json!({}), REFRESH_TIMEOUT)
        .await
    {
        let prev = lock(&shared.snapshot).general.clone();
        if let Some(general) = parse_general(&value, 0, prev.as_ref()) {
            shared.mutate(|s| {
                s.general = Some(general);
            });
        }
    }
    if let Ok(value) = client
        .call_timeout("proxy.groups", json!({}), REFRESH_TIMEOUT)
        .await
    {
        apply_proxy_groups_snapshot(shared, &value);
    }
    if let Ok(value) = client
        .call_timeout("proxy.states", json!({}), REFRESH_TIMEOUT)
        .await
    {
        apply_proxy_states(shared, &value);
    }
    if let Ok(value) = client
        .call_timeout("engine.state", json!({}), REFRESH_TIMEOUT)
        .await
    {
        if let Some(status) = parse_engine_status(&value) {
            apply_engine_status(shared, status);
        }
    }
    shared.mutate(|s| {
        s.last_seen = Some(now_millis());
    });
}

fn hello_params() -> Value {
    json!({
        "protocol": { "min": 1, "max": 1 },
        "client": { "name": "flclash-rs", "version": env!("CARGO_PKG_VERSION") },
        "capabilities": [],
    })
}

fn core_hello_from_value(value: &Value) -> CoreHello {
    let server = value.get("server");
    let version = server
        .and_then(|s| s.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let build = server
        .and_then(|s| s.get("build"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let engine = server
        .and_then(|s| s.get("implementation"))
        .and_then(Value::as_str)
        .unwrap_or("concord")
        .to_string();
    let platform = value
        .get("platform")
        .and_then(|p| p.get("os"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let protocol = value.get("protocol").and_then(Value::as_i64).unwrap_or(1);
    CoreHello {
        version: if version.is_empty() { build } else { version },
        platform,
        engine,
        protocol,
    }
}

fn fault_to_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Object(map) => {
            let service = map.get("service").and_then(Value::as_str).unwrap_or("");
            let name = map.get("name").and_then(Value::as_str).unwrap_or("");
            let reason = map.get("reason").and_then(Value::as_str).unwrap_or("");
            let message = map.get("message").and_then(Value::as_str).unwrap_or("");
            let mut label = service.to_string();
            if !name.is_empty() {
                if label.is_empty() {
                    label = name.to_string();
                } else {
                    label = format!("{label}/{name}");
                }
            }
            let detail = if !message.is_empty() { message } else { reason };
            match (label.is_empty(), detail.is_empty()) {
                (false, false) => format!("{label}: {detail}"),
                (false, true) => label,
                (true, false) => detail.to_string(),
                (true, true) => serde_json::to_string(map).unwrap_or_default(),
            }
        }
        other => other.to_string(),
    }
}

fn parse_engine_status(value: &Value) -> Option<EngineStatus> {
    let obj = value.get("snapshot").unwrap_or(value);
    let state = match obj.get("state").and_then(Value::as_str)? {
        "created" => EngineState::Created,
        "initialized" => EngineState::Initialized,
        "configured" => EngineState::Configured,
        "running" => EngineState::Running,
        "failed" => EngineState::Failed,
        _ => return None,
    };
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let faults = obj
        .get("faults")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(fault_to_string).collect())
        .unwrap_or_default();
    Some(EngineStatus {
        state,
        kind,
        faults,
    })
}

fn apply_engine_status(shared: &Shared, status: EngineStatus) {
    let mut became_failed = false;
    let mut became_degraded = false;
    let mut faults = Vec::new();
    shared.mutate(|s| {
        let was_failed = s.engine.state == EngineState::Failed;
        let became = status.state == EngineState::Failed
            && (!was_failed || s.engine.faults != status.faults);
        if became {
            became_failed = true;
            faults = status.faults.clone();
        } else if status.state == EngineState::Running
            && !status.faults.is_empty()
            && s.engine.faults != status.faults
        {
            // Engine is up but a service (e.g. TUN without privileges) failed.
            became_degraded = true;
            faults = status.faults.clone();
        }
        s.engine = status;
    });
    if became_failed {
        let detail = if faults.is_empty() {
            "引擎启动失败".to_string()
        } else {
            format!("引擎启动失败: {}", faults.join("; "))
        };
        shared.notice(NoticeLevel::Error, detail);
    } else if became_degraded {
        shared.notice(
            NoticeLevel::Warning,
            format!("引擎运行中，但部分服务未生效: {}", faults.join("; ")),
        );
    }
}

fn parse_general(
    value: &Value,
    seq_hint: u64,
    prev: Option<&GeneralState>,
) -> Option<GeneralState> {
    if !value.is_object() {
        return None;
    }
    let mut general = prev.cloned().unwrap_or_default();
    let seq = match value.get("seq").and_then(Value::as_u64) {
        Some(seq) if seq > 0 => seq,
        _ => seq_hint.max(general.seq),
    };
    general.seq = seq;
    if let Some(v) = value.get("port").and_then(Value::as_u64) {
        general.port = v as u16;
    }
    if let Some(v) = value.get("socksPort").and_then(Value::as_u64) {
        general.socks_port = v as u16;
    }
    if let Some(v) = value.get("mixedPort").and_then(Value::as_u64) {
        general.mixed_port = v as u16;
    }
    if let Some(v) = value.get("allowLan").and_then(Value::as_bool) {
        general.allow_lan = v;
    }
    if let Some(v) = value.get("bindAddress").and_then(Value::as_str) {
        general.bind_address = v.to_string();
    }
    if let Some(v) = value.get("mode").and_then(Value::as_str) {
        general.mode = match v {
            "global" => CoreMode::Global,
            "direct" => CoreMode::Direct,
            _ => CoreMode::Rule,
        };
    }
    if let Some(v) = value.get("logLevel").and_then(Value::as_str) {
        general.log_level = match v {
            "debug" => LogLevel::Debug,
            "info" => LogLevel::Info,
            "warning" | "warn" => LogLevel::Warning,
            "error" => LogLevel::Error,
            "silent" => LogLevel::Silent,
            _ => general.log_level,
        };
    }
    if let Some(v) = value.get("ipv6").and_then(Value::as_bool) {
        general.ipv6 = v;
    }
    if let Some(v) = value.get("unifiedDelay").and_then(Value::as_bool) {
        general.unified_delay = v;
    }
    if let Some(v) = value.get("tcpConcurrent").and_then(Value::as_bool) {
        general.tcp_concurrent = v;
    }
    if let Some(v) = value.get("findProcessMode").and_then(Value::as_str) {
        general.find_process_mode = match v {
            "always" => FindProcessMode::Always,
            "strict" => FindProcessMode::Strict,
            _ => FindProcessMode::Off,
        };
    }
    if let Some(selections) = value.get("selections").and_then(Value::as_object) {
        general.selections = selections
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect();
    }
    Some(general)
}

fn string_list(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn opt_string(value: &Value, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    }
}

fn warnings_from_value(value: &Value) -> Vec<Warning> {
    let Some(items) = value.get("warnings").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let subject = match obj.get("subject") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Object(map)) => {
                    let kind = map.get("kind").and_then(Value::as_str).unwrap_or("").trim();
                    let name = map.get("name").and_then(Value::as_str).unwrap_or("").trim();
                    match (kind.is_empty(), name.is_empty()) {
                        (false, false) => Some(format!("{kind}:{name}")),
                        (true, false) => Some(name.to_string()),
                        (false, true) => Some(kind.to_string()),
                        (true, true) => None,
                    }
                }
                _ => None,
            };
            Some(Warning {
                level: obj
                    .get("level")
                    .and_then(Value::as_str)
                    .unwrap_or("warning")
                    .to_string(),
                code: opt_string(item, "code"),
                path: obj
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                message: obj
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                key: opt_string(item, "key"),
                subject,
            })
        })
        .collect()
}

// -- proxies ---------------------------------------------------------------

fn apply_proxy_groups_snapshot(shared: &Shared, value: &Value) {
    let mut groups = Vec::new();
    if let Some(items) = value.get("groups").and_then(Value::as_array) {
        for item in items {
            if let Ok(info) = serde_json::from_value::<GroupInfo>(item.clone()) {
                if !info.name.is_empty() {
                    groups.push(info);
                }
            }
        }
    }
    let mut nodes = Vec::new();
    if let Some(items) = value.get("nodes").and_then(Value::as_array) {
        for item in items {
            if let Ok(info) = serde_json::from_value::<NodeInfo>(item.clone()) {
                if !info.name.is_empty() {
                    nodes.push(info);
                }
            }
        }
    }
    let mut order = string_list(value, "order");
    if order.is_empty() {
        order = groups.iter().map(|g| g.name.clone()).collect();
    }
    let groups = {
        // Keep `order` limited to groups that actually exist and append any
        // group the order forgot, so the GUI never renders an inconsistent
        // tree.
        let mut ordered = Vec::with_capacity(groups.len());
        let mut remaining: Vec<GroupInfo> = groups;
        for name in &order {
            if let Some(pos) = remaining.iter().position(|g| &g.name == name) {
                ordered.push(remaining.remove(pos));
            }
        }
        ordered.extend(remaining);
        ordered
    };
    let order = groups.iter().map(|g| g.name.clone()).collect();
    shared.mutate(|s| {
        s.proxy_groups = ProxyGroups {
            order,
            groups,
            nodes,
        };
    });
}

fn apply_proxy_delta(shared: &Shared, value: &Value) {
    let Some(obj) = value.as_object() else {
        return;
    };
    let mut snap = lock(&shared.snapshot);
    let groups = &mut snap.proxy_groups;
    if let Some(order) = obj.get("order").and_then(Value::as_array) {
        groups.order = order
            .iter()
            .filter_map(|item| item.as_str().map(|s| s.to_string()))
            .collect();
    }
    if let Some(items) = obj.get("groups").and_then(Value::as_array) {
        for item in items {
            if let Ok(info) = serde_json::from_value::<GroupInfo>(item.clone()) {
                if info.name.is_empty() {
                    continue;
                }
                if let Some(pos) = groups.groups.iter().position(|g| g.name == info.name) {
                    groups.groups[pos] = info;
                } else {
                    groups.groups.push(info);
                }
            }
        }
    }
    if let Some(items) = obj.get("nodes").and_then(Value::as_array) {
        for item in items {
            if let Ok(info) = serde_json::from_value::<NodeInfo>(item.clone()) {
                if info.name.is_empty() {
                    continue;
                }
                if let Some(pos) = groups.nodes.iter().position(|n| n.name == info.name) {
                    groups.nodes[pos] = info;
                } else {
                    groups.nodes.push(info);
                }
            }
        }
    }
    if let Some(removed) = obj.get("removed").and_then(Value::as_array) {
        let names: Vec<String> = removed
            .iter()
            .filter_map(|item| item.as_str().map(|s| s.to_string()))
            .collect();
        if !names.is_empty() {
            groups.groups.retain(|g| !names.contains(&g.name));
            groups.nodes.retain(|n| !names.contains(&n.name));
            groups.order.retain(|name| !names.contains(name));
        }
    }
    // Keep the order list consistent with the group list.
    let known: BTreeSet<String> = groups.groups.iter().map(|g| g.name.clone()).collect();
    groups.order.retain(|name| known.contains(name));
    for group in &groups.groups {
        if !groups.order.contains(&group.name) {
            groups.order.push(group.name.clone());
        }
    }
}

fn apply_proxy_states(shared: &Shared, value: &Value) {
    let Some(items) = value.get("proxies").and_then(Value::as_array) else {
        return;
    };
    let mut states = BTreeMap::new();
    for item in items {
        let Ok(mut state) = serde_json::from_value::<ProxyState>(item.clone()) else {
            continue;
        };
        if state.name.is_empty() {
            continue;
        }
        if state.history.len() > DELAY_HISTORY_MAX {
            let drop_count = state.history.len() - DELAY_HISTORY_MAX;
            state.history.drain(0..drop_count);
        }
        states.insert(state.name.clone(), state);
    }
    shared.mutate(|s| {
        s.proxy_states = states;
    });
}

/// Core delay values: milliseconds when positive, `-1` timeout, `-2` failure.
/// The model uses `0` for failure and negative values for timeout.
fn normalize_delay(value: i32) -> i64 {
    if value > 0 {
        value as i64
    } else if value == -1 {
        -1
    } else {
        0
    }
}

fn merge_delay_result(shared: &Shared, name: &str, value: i32) {
    if name.is_empty() {
        return;
    }
    let record = DelayRecord {
        time: now_millis(),
        delay: normalize_delay(value),
    };
    let mut snap = lock(&shared.snapshot);
    let state = snap
        .proxy_states
        .entry(name.to_string())
        .or_insert_with(|| ProxyState {
            name: name.to_string(),
            ..Default::default()
        });
    state.alive = value > 0;
    state.history.push(record);
    if state.history.len() > DELAY_HISTORY_MAX {
        let drop_count = state.history.len() - DELAY_HISTORY_MAX;
        state.history.drain(0..drop_count);
    }
}

// -- traffic / connections / logs / dns -----------------------------------

fn apply_traffic_sample(shared: &Shared, item: &Value) {
    let Some(obj) = item.as_object() else {
        return;
    };
    if !obj.contains_key("up")
        && !obj.contains_key("down")
        && !obj.contains_key("totalUp")
        && !obj.contains_key("totalDown")
    {
        return;
    }
    let traffic = Traffic {
        up: obj.get("up").and_then(Value::as_u64).unwrap_or(0),
        down: obj.get("down").and_then(Value::as_u64).unwrap_or(0),
        total_up: obj.get("totalUp").and_then(Value::as_u64).unwrap_or(0),
        total_down: obj.get("totalDown").and_then(Value::as_u64).unwrap_or(0),
    };
    let now = now_millis();
    let mut snap = lock(&shared.snapshot);
    snap.traffic = traffic;
    snap.traffic_history.push_back(TrafficPoint {
        time: now,
        up: traffic.up,
        down: traffic.down,
    });
    while snap.traffic_history.len() > TRAFFIC_HISTORY_MAX {
        snap.traffic_history.pop_front();
    }
    snap.last_seen = Some(now);
}

fn apply_connection_delta(shared: &Shared, value: &Value) {
    let mut snap = lock(&shared.snapshot);
    let mut opened = false;
    if let Some(items) = value.get("opened").and_then(Value::as_array) {
        for item in items {
            let Some(info) = parse_connection(item) else {
                continue;
            };
            if let Some(pos) = snap.connections.iter().position(|c| c.id == info.id) {
                snap.connections[pos] = info;
            } else {
                snap.connections.push(info);
            }
            opened = true;
        }
    }
    if let Some(items) = value.get("counters").and_then(Value::as_array) {
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let upload = item.get("upload").and_then(Value::as_u64).unwrap_or(0);
            let download = item.get("download").and_then(Value::as_u64).unwrap_or(0);
            if let Some(conn) = snap.connections.iter_mut().find(|c| c.id == id) {
                conn.upload = upload;
                conn.download = download;
            }
        }
    }
    // `ended` carries the close reason for ids that follow in `closed`; the
    // model has no field for it, so only `closed` needs applying.
    if let Some(items) = value.get("closed").and_then(Value::as_array) {
        let ids: Vec<u64> = items.iter().filter_map(Value::as_u64).collect();
        if !ids.is_empty() {
            snap.connections.retain(|c| !ids.contains(&c.id));
        }
    }
    if let Some(items) = value.get("connections").and_then(Value::as_array) {
        let mut list = Vec::with_capacity(items.len());
        for item in items {
            if let Some(info) = parse_connection(item) {
                list.push(info);
            }
        }
        snap.connections = list;
        opened = true;
    }
    if opened {
        // Newest first, with the id as a stable tie-breaker.
        snap.connections
            .sort_by(|a, b| b.start.cmp(&a.start).then(b.id.cmp(&a.id)));
    }
    update_conn_stats_locked(&mut snap);
}

fn update_conn_stats_locked(snap: &mut EngineSnapshot) {
    snap.conn_stats.open = snap.connections.len() as u64;
    snap.conn_stats.udp_flows = snap
        .connections
        .iter()
        .filter(|c| c.network.eq_ignore_ascii_case("udp"))
        .count() as u64;
}

/// Parse one core `ConnectionInfo` into the model type, translating the few
/// fields whose core representation differs from the model (nullable string
/// `specialRules`, geoip arrays, structured `failure`, flat `providerChains`).
fn parse_connection(item: &Value) -> Option<ConnectionInfo> {
    let mut obj = item.as_object()?.clone();

    // specialRules: `Option<String>` in the schema; the model wants a list.
    if let Some(raw) = obj.get("specialRules").cloned() {
        let mut rules: Vec<Value> = Vec::new();
        match raw {
            Value::Null => {}
            Value::String(text) => {
                let text = text.trim();
                if !text.is_empty() {
                    match serde_json::from_str::<Value>(text) {
                        Ok(Value::Array(items)) => {
                            for item in &items {
                                push_rule_text(&mut rules, item);
                            }
                        }
                        Ok(parsed) => push_rule_text(&mut rules, &parsed),
                        Err(_) => rules.push(Value::String(text.to_string())),
                    }
                }
            }
            Value::Array(items) => {
                for item in &items {
                    push_rule_text(&mut rules, item);
                }
            }
            other => push_rule_text(&mut rules, &other),
        }
        obj.insert("specialRules".into(), Value::Array(rules));
    }

    // GeoIP fields arrive as string arrays; the model stores display strings.
    for key in ["sourceGeoIp", "destinationGeoIp"] {
        if let Some(raw) = obj.get(key).cloned() {
            let joined = match raw {
                Value::Null => None,
                Value::String(text) => {
                    let text = text.trim();
                    if text.is_empty() {
                        None
                    } else {
                        Some(text.to_string())
                    }
                }
                Value::Array(items) => {
                    let parts: Vec<String> = items
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect();
                    if parts.is_empty() {
                        None
                    } else {
                        Some(parts.join(", "))
                    }
                }
                other => Some(other.to_string()),
            };
            match joined {
                Some(text) => {
                    obj.insert(key.into(), Value::String(text));
                }
                None => {
                    obj.remove(key);
                }
            }
        }
    }

    // failure: structured object in the schema; a short display string in the
    // model.
    if let Some(raw) = obj.get("failure").cloned() {
        let short = match &raw {
            Value::Null => None,
            Value::String(text) => {
                let text = text.trim();
                if text.is_empty() {
                    None
                } else {
                    Some(text.to_string())
                }
            }
            Value::Object(map) => {
                let kind = map.get("kind").and_then(Value::as_str).unwrap_or("").trim();
                let message = map
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                match (kind.is_empty(), message.is_empty()) {
                    (false, false) => Some(format!("{kind}: {message}")),
                    (false, true) => Some(kind.to_string()),
                    (true, false) => Some(message.to_string()),
                    (true, true) => None,
                }
            }
            other => Some(other.to_string()),
        };
        match short {
            Some(text) => {
                obj.insert("failure".into(), Value::String(text));
            }
            None => {
                obj.remove("failure");
            }
        }
    }

    // providerChains: schema sends `[provider, ...]`; the model stores lists.
    if let Some(Value::Array(items)) = obj.get("providerChains").cloned() {
        let mut chains: Vec<Value> = Vec::with_capacity(items.len());
        for item in items {
            if item.is_array() {
                chains.push(item);
            } else if let Some(text) = item.as_str() {
                chains.push(Value::Array(vec![Value::String(text.to_string())]));
            }
        }
        obj.insert("providerChains".into(), Value::Array(chains));
    }

    serde_json::from_value::<ConnectionInfo>(Value::Object(obj)).ok()
}

fn push_rule_text(rules: &mut Vec<Value>, item: &Value) {
    match item {
        Value::Null => {}
        Value::String(text) => {
            let text = text.trim();
            if !text.is_empty() {
                rules.push(Value::String(text.to_string()));
            }
        }
        Value::Object(map) => {
            let label = map
                .get("type")
                .and_then(Value::as_str)
                .or_else(|| map.get("name").and_then(Value::as_str))
                .unwrap_or("");
            let payload = map
                .get("payload")
                .and_then(Value::as_str)
                .or_else(|| map.get("value").and_then(Value::as_str))
                .unwrap_or("");
            let text = match (label.is_empty(), payload.is_empty()) {
                (false, false) => format!("{label}:{payload}"),
                (false, true) => label.to_string(),
                (true, false) => payload.to_string(),
                (true, true) => item.to_string(),
            };
            rules.push(Value::String(text));
        }
        other => rules.push(Value::String(other.to_string())),
    }
}

fn parse_log_entry(item: &Value) -> Option<LogEntry> {
    let obj = item.as_object()?;
    let text = obj
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let time = obj
        .get("time")
        .and_then(Value::as_i64)
        .unwrap_or_else(now_millis);
    let level = match obj.get("level").and_then(Value::as_str).unwrap_or("info") {
        "debug" => LogLevel::Debug,
        "info" => LogLevel::Info,
        "warning" | "warn" => LogLevel::Warning,
        "error" => LogLevel::Error,
        "silent" => LogLevel::Silent,
        _ => LogLevel::Unknown,
    };
    Some(LogEntry { level, time, text })
}

fn parse_dns_entry(item: &Value) -> Option<DnsEntry> {
    let obj = item.as_object()?;
    let domain = obj
        .get("domain")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let answers = obj
        .get("answers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|answer| match answer {
                    Value::String(text) => Some(text.clone()),
                    Value::Null => None,
                    other => Some(other.to_string()),
                })
                .collect()
        })
        .unwrap_or_default();
    Some(DnsEntry {
        id: obj.get("id").and_then(Value::as_u64).unwrap_or(0),
        domain,
        qtype: obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        initiator: obj
            .get("initiator")
            .and_then(Value::as_str)
            .unwrap_or("other")
            .to_string(),
        upstream: obj
            .get("upstream")
            .and_then(Value::as_str)
            .map(|s| s.to_string()),
        cached: obj.get("cached").and_then(Value::as_bool).unwrap_or(false),
        answers,
        rcode: opt_string(item, "rcode"),
        error: obj
            .get("error")
            .and_then(Value::as_str)
            .map(|s| s.to_string()),
        delay: obj.get("delay").and_then(Value::as_i64).unwrap_or(0),
        time: obj
            .get("time")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_millis),
    })
}

// -- outbound IP -----------------------------------------------------------

fn parse_outbound_ip_body(url: &str, body: &str) -> Option<String> {
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    if body.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<Value>(body) {
            for key in ["ip", "query", "origin", "address"] {
                if let Some(ip) = value.get(key).and_then(Value::as_str) {
                    let ip = ip.trim();
                    if !ip.is_empty() && ip.parse::<std::net::IpAddr>().is_ok() {
                        return Some(ip.to_string());
                    }
                }
            }
        }
    }
    if url.contains("cdn-cgi/trace") {
        for line in body.lines() {
            if let Some(ip) = line.trim().strip_prefix("ip=") {
                let ip = ip.trim();
                if !ip.is_empty() {
                    return Some(ip.to_string());
                }
            }
        }
    }
    if let Ok(ip) = body.parse::<std::net::IpAddr>() {
        return Some(ip.to_string());
    }
    // Some providers wrap the address in quotes in a one-line plain body.
    let cleaned = body.trim_matches('"').trim();
    if let Ok(ip) = cleaned.parse::<std::net::IpAddr>() {
        return Some(ip.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::test_support;

    fn test_worker(dir: &tempfile::TempDir) -> Worker {
        let paths = Paths::discover().with_data_dir(dir.path());
        let store = Arc::new(Store::open(&paths.database_path).unwrap());
        let (commands, _command_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            paths: paths.clone(),
            store: Arc::clone(&store),
            snapshot: Mutex::new(EngineSnapshot::default()),
            snapshot_override: RwLock::new(None),
            commands,
            runtime: Arc::new(Mutex::new(None)),
            closing: AtomicBool::new(false),
            shutdown_done: AtomicBool::new(false),
            session_gen: AtomicU64::new(0),
            session_core: Mutex::new(None),
            notice_seq: AtomicU64::new(0),
            passive: AtomicBool::new(false),
        });
        Worker {
            shared,
            paths,
            store,
            session: None,
            last_profile: None,
        }
    }

    /// A core that finishes the IPC handshake but never answers watch opens
    /// must not hold session startup (and `apply_inner`) past the open budget.
    #[tokio::test]
    async fn open_watches_stays_within_its_budget_on_a_silent_core() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let token = "00112233445566778899aabbccddeeff";
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _held = test_support::handshake_as_core(stream, token).await;
            std::future::pending::<()>().await;
        });
        let stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        let client = IpcClient::accept_handshake(stream, token).await.unwrap();
        let worker = test_worker(&dir);
        let started = std::time::Instant::now();
        tokio::time::timeout(
            WATCH_OPEN_BUDGET + Duration::from_secs(4),
            worker.open_watches(&client),
        )
        .await
        .expect("open_watches must return within its budget");
        let elapsed = started.elapsed();
        assert!(
            elapsed < WATCH_OPEN_BUDGET + Duration::from_secs(2),
            "open_watches took {elapsed:?}"
        );
        assert!(
            elapsed >= WATCH_OPEN_BUDGET - Duration::from_millis(200),
            "open_watches returned before the budget was consumed: {elapsed:?}"
        );
        server.abort();
    }

    #[test]
    fn failed_apply_shows_as_failed_but_never_downgrades_running() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker(&dir);
        worker.shared.mutate(|s| {
            s.connected = true;
            s.engine.state = EngineState::Initialized;
        });
        assert!(!worker.fail_apply("应用配置失败", &crate::error::CoreError::ipc("boom")));
        assert_eq!(
            worker.shared.snapshot_clone().engine.state,
            EngineState::Failed
        );
        worker.shared.mutate(|s| s.engine.state = EngineState::Running);
        worker.mark_apply_failed();
        assert_eq!(
            worker.shared.snapshot_clone().engine.state,
            EngineState::Running
        );
    }

    #[test]
    fn applying_is_reported_only_for_apply_and_start_commands() {
        assert!(marks_applying(&Command::Connect { ack: None }));
        assert!(marks_applying(&Command::StartEngine));
        assert!(marks_applying(&Command::ApplyProfile {
            profile_id: 1,
            start: true
        }));
        assert!(marks_applying(&Command::Reapply));
        assert!(!marks_applying(&Command::StopEngine));
        assert!(!marks_applying(&Command::Disconnect { ack: None }));
        assert!(!marks_applying(&Command::SetMode {
            mode: CoreMode::Global
        }));
        assert!(!marks_applying(&Command::RefreshStates));
        assert!(!marks_applying(&Command::TestDelays {
            proxies: vec![],
            url: None,
            timeout_ms: None
        }));
    }

    #[test]
    fn config_applied_tracks_the_configured_or_running_engine() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker(&dir);
        assert!(!worker.config_applied());
        worker.shared.mutate(|s| {
            s.general = Some(GeneralState {
                mode: CoreMode::Rule,
                ..Default::default()
            })
        });
        // A purely optimistic `general` (no ports) is not a configured engine.
        assert!(!worker.config_applied());
        worker.shared.mutate(|s| {
            if let Some(g) = s.general.as_mut() {
                g.mixed_port = 7890;
            }
        });
        assert!(worker.config_applied());
        worker.shared.mutate(|s| {
            s.general = None;
            s.engine.state = EngineState::Configured;
        });
        assert!(worker.config_applied());
        worker.shared.mutate(|s| s.engine.state = EngineState::Initialized);
        assert!(!worker.config_applied());
    }

    /// Regression: toggling the mode while the engine is stopped used to
    /// spawn a core via `ensure_session`, leave it unconfigured with
    /// `connected == true`, and the UI showed "连接中" forever.
    #[tokio::test]
    async fn set_mode_without_an_applied_config_persists_without_spawning_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut worker = test_worker(&dir);
        worker.cmd_set_mode(CoreMode::Global).await;
        let snap = worker.shared.snapshot_clone();
        assert!(worker.session.is_none());
        assert!(!snap.connected);
        assert!(!snap.core_running);
        assert_eq!(snap.general.as_ref().map(|g| g.mode), Some(CoreMode::Global));
        assert_eq!(worker.store.load_settings().unwrap().mode, CoreMode::Global);
    }

    /// Regression (Round 12; user repo: open the app without connecting, click
    /// the proxies menu, and the page spun on "正在连接核心…" forever): the
    /// proxies page polls `refresh_states` every 2 s while visible, and the
    /// poll used to go through `ensure_session`, spawning an unconfigured core
    /// (`connected == true`, `Initialized`) that the page rendered as
    /// "connecting". A stopped engine has nothing to refresh and must stay
    /// silent and session-less.
    #[tokio::test]
    async fn refresh_states_without_a_running_engine_does_not_spawn_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut worker = test_worker(&dir);
        worker.cmd_refresh_states().await;
        let snap = worker.shared.snapshot_clone();
        assert!(worker.session.is_none());
        assert!(!snap.connected);
        assert!(!snap.core_running);

        // Even a stale connected/Initialized snapshot (left behind by an older
        // ensure-session path) must not turn a poll into a core spawn.
        worker.shared.mutate(|s| {
            s.connected = true;
            s.core_running = true;
            s.engine.state = EngineState::Initialized;
            s.proxy_groups = ProxyGroups::default();
        });
        worker.cmd_refresh_states().await;
        assert!(worker.session.is_none());
    }

    /// The other non-apply commands the pages trigger must not spawn a core
    /// either: local-only state is updated in place, and a stopped engine's
    /// exit-IP probe reports an error instead of starting a session.
    #[tokio::test]
    async fn auxiliary_commands_without_a_session_do_not_spawn_a_core() {
        let dir = tempfile::tempdir().unwrap();
        let mut worker = test_worker(&dir);
        worker.shared.mutate(|s| {
            s.traffic.total_up = 1234;
            s.traffic.total_down = 5678;
            s.connections.push(ConnectionInfo {
                id: 7,
                ..Default::default()
            });
            s.conn_stats.open = 1;
        });
        worker.cmd_reset_traffic().await;
        worker.cmd_close_connections(Vec::new()).await;
        worker.cmd_stop().await;
        worker.cmd_simple("dns.clearCache", json!({}), "清除 DNS 缓存失败").await;
        worker.cmd_probe_outbound(None).await;

        let snap = worker.shared.snapshot_clone();
        assert!(worker.session.is_none());
        assert!(!snap.connected);
        assert!(!snap.core_running);
        assert_eq!(snap.traffic.total_up, 0);
        assert_eq!(snap.traffic.total_down, 0);
        assert!(snap.connections.is_empty());
        assert_eq!(snap.conn_stats.open, 0);
        assert!(!snap.outbound_probing);
        assert!(snap.outbound_probe_error.is_some());
    }

    const PREVIEW_YAML: &str = r#"
proxies:
  - {name: first, type: ss, server: 1.1.1.1, port: 443, cipher: aes-128-gcm, password: pw}
  - {name: second, type: ss, server: 1.1.1.2, port: 443, cipher: aes-128-gcm, password: pw}
proxy-groups:
  - {name: SELECT, type: select, proxies: [first, second]}
  - {name: AUTO, type: url-test, proxies: [first, second], url: "https://cp.cloudflare.com/generate_204", interval: 600}
rules:
  - MATCH,SELECT
"#;

    /// Seeds a URL profile whose file holds `PREVIEW_YAML` and makes it the
    /// current profile.
    fn seed_preview_profile(worker: &Worker, selected: &[(&str, &str)]) {
        let mut profile = Profile::new_url("Demo", "https://example.com/sub.yaml");
        profile.id = 7;
        for (group, proxy) in selected {
            profile
                .selected_map
                .insert((*group).to_string(), (*proxy).to_string());
        }
        worker.store.upsert_profile(&profile).unwrap();
        let mut settings = AppSettings::default();
        settings.current_profile_id = Some(7);
        worker.store.save_settings(&settings).unwrap();
        std::fs::create_dir_all(&worker.paths.profiles_dir).unwrap();
        std::fs::write(worker.paths.profile_file(7), PREVIEW_YAML).unwrap();
    }

    /// Polling while the engine is stopped previews the current profile's
    /// groups and nodes (with the persisted selections), without spawning a
    /// core, so the proxies page can be used before clicking connect.
    #[tokio::test]
    async fn refresh_states_while_stopped_previews_the_profile_groups() {
        let dir = tempfile::tempdir().unwrap();
        let mut worker = test_worker(&dir);
        seed_preview_profile(&worker, &[("SELECT", "second")]);

        worker.cmd_refresh_states().await;

        let snap = worker.shared.snapshot_clone();
        assert!(worker.session.is_none());
        assert!(!snap.connected);
        assert!(!snap.core_running);
        assert_eq!(snap.proxy_groups.order, vec!["SELECT", "AUTO"]);
        assert_eq!(snap.proxy_groups.groups[0].now.as_deref(), Some("second"));
        assert_eq!(snap.proxy_groups.groups[1].now, None);
        let nodes: Vec<_> = snap
            .proxy_groups
            .nodes
            .iter()
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(nodes, vec!["first", "second"]);
    }

    /// Picking a node while stopped persists it to the profile (so the next
    /// connect applies it) and never spawns a core.
    #[tokio::test]
    async fn selecting_a_node_while_stopped_persists_it_for_the_next_connect() {
        let dir = tempfile::tempdir().unwrap();
        let mut worker = test_worker(&dir);
        seed_preview_profile(&worker, &[("SELECT", "second")]);
        worker.cmd_refresh_states().await;

        worker.cmd_select("SELECT", "first").await;

        assert!(worker.session.is_none());
        let snap = worker.shared.snapshot_clone();
        assert_eq!(snap.proxy_groups.groups[0].now.as_deref(), Some("first"));
        assert!(!snap.connected);
        let stored = worker.store.get_profile(7).unwrap().unwrap();
        assert_eq!(
            stored.selected_map.get("SELECT").map(String::as_str),
            Some("first")
        );

        // The preview poll keeps the new pick: selected_map is the source.
        worker.cmd_refresh_states().await;
        assert_eq!(
            worker.shared.snapshot_clone().proxy_groups.groups[0]
                .now
                .as_deref(),
            Some("first")
        );
    }
}
