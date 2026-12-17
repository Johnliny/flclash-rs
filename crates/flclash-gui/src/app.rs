//! Application shell: window chrome, sidebar navigation, action dispatch,
//! automation (`--screenshot` / `--demo`), theme, tray and profile lifecycle.
//!
//! Owner: lead. Pages are rendered inside [`PageCtx`]; pages push [`AppAction`]s
//! for shell-coordinated operations.
//!
//! Lifecycle notes (eframe 0.38):
//! * `eframe::App::logic` runs before every `ui` pass and keeps running while
//!   the window is hidden (tray). Shell state machine, tray/signal polling and
//!   automation live there so close-to-tray keeps working.
//! * `eframe::App::ui` only draws (plus issues screenshot requests).

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Context, Rect, RichText, Ui};
use flclash_core::auto_update::AutoUpdateScheduler;
use flclash_core::engine::Engine;
use flclash_core::helper::{self, HelperStatus};
use flclash_core::model::*;
use flclash_core::paths::Paths;
use flclash_core::profile;
use flclash_core::store::Store;
use flclash_core::system::single_instance::{InstanceGuard, SignalListener};
use flclash_core::system::tray::{self, TrayEvent, TrayHandle, TrayState};
use flclash_core::system::{autostart, system_proxy};

use crate::components::{self, ToastItem};
use crate::demo::{self, Automation, AutoState, DemoStep, WaitCond};
use crate::i18n::tr;
use crate::pages;
use crate::theme::{self, Theme};

/// Version shown in the sidebar footer.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Proxies,
    Profiles,
    Requests,
    Logs,
    Settings,
    About,
}

impl Page {
    pub fn icon(self) -> &'static str {
        match self {
            Page::Dashboard => egui_phosphor::regular::HOUSE,
            Page::Proxies => egui_phosphor::regular::SHARE_NETWORK,
            Page::Profiles => egui_phosphor::regular::STACK,
            Page::Requests => egui_phosphor::regular::SWAP,
            Page::Logs => egui_phosphor::regular::SCROLL,
            Page::Settings => egui_phosphor::regular::GEAR_SIX,
            Page::About => egui_phosphor::regular::INFO,
        }
    }

    pub fn title(self, lang: Lang) -> &'static str {
        match self {
            Page::Dashboard => tr(lang, "仪表盘", "Dashboard"),
            Page::Proxies => tr(lang, "代理", "Proxies"),
            Page::Profiles => tr(lang, "配置", "Profiles"),
            Page::Requests => tr(lang, "请求", "Requests"),
            Page::Logs => tr(lang, "日志", "Logs"),
            Page::Settings => tr(lang, "设置", "Settings"),
            Page::About => tr(lang, "关于", "About"),
        }
    }

    fn nav_items() -> [(Page, &'static str, &'static str); 5] {
        [
            (Page::Dashboard, "仪表盘", "Dashboard"),
            (Page::Proxies, "代理", "Proxies"),
            (Page::Profiles, "配置", "Profiles"),
            (Page::Requests, "请求", "Requests"),
            (Page::Logs, "日志", "Logs"),
        ]
    }

    fn footer_items() -> [(Page, &'static str, &'static str); 2] {
        [(Page::Settings, "设置", "Settings"), (Page::About, "关于", "About")]
    }
}

/// Shell-coordinated actions pushed by pages.
#[derive(Clone, Debug)]
pub enum AppAction {
    /// Navigate to another page (used by sidebar links inside pages, e.g.
    /// "关于" on the settings page or "查看全部" shortcuts).
    SwitchPage(Page),
    StartEngine,
    StopEngine,
    ApplyProfile(i64),
    RefreshProfile(i64),
    DeleteProfile(i64),
    AddProfileUrl { label: String, url: String },
    AddProfileFile { label: String, path: String },
    AddProfileCustom { label: String, content: String },
    SaveProfileContent { id: i64, content: String },
    SettingsChanged { apply: bool },
    SetSystemProxy(bool),
    SetAutostart(bool),
    /// Install the privileged helper systemd service (TUN without root app).
    InstallHelper,
    /// Uninstall the privileged helper systemd service.
    UninstallHelper,
    UpdateGeo(String),
    OpenUrl(String),
    Toast { text: String, level: NoticeLevel },
    Quit,
}

/// Data passed to every page during a frame.
pub struct PageCtx<'a> {
    pub paths: &'a Paths,
    pub store: &'a Arc<Store>,
    pub engine: &'a Arc<Engine>,
    /// Snapshot the page should render: the synthetic fixture during `--demo
    /// synthetic`, otherwise the live engine snapshot.
    pub snapshot: Arc<EngineSnapshot>,
    pub settings: &'a mut AppSettings,
    pub lang: Lang,
    pub dark: bool,
    pub theme: &'a Theme,
    pub profiles: &'a [Profile],
    /// Privileged helper (TUN) status for the current frame.
    pub helper: HelperStatus,
    /// True while an install/uninstall elevation command is running.
    pub helper_busy: bool,
    pub actions: &'a mut Vec<AppAction>,
    pub now_ms: i64,
}

#[derive(Default)]
pub struct PageState {
    pub dashboard: pages::dashboard::State,
    pub proxies: pages::proxies::State,
    pub profiles: pages::profiles::State,
    pub requests: pages::requests::State,
    pub logs: pages::logs::State,
    pub settings: pages::settings::State,
    pub about: pages::about::State,
}

/// Messages from background tasks back to the shell.
#[derive(Clone, Debug)]
pub enum ShellEvent {
    ReloadProfiles,
    Reapply,
    SetCurrentProfile(i64),
    Toast { text: String, level: NoticeLevel },
    ReloadSettings,
    /// A profile edit failed to save; re-open the YAML editor with the user's
    /// content preserved and the error shown inline.
    ProfileSaveFailed {
        id: i64,
        content: String,
        error: String,
    },
    /// A scheduled subscription refresh finished (success or failure).
    AutoUpdateDone {
        id: i64,
        ok: bool,
        error: String,
    },
    /// Refreshed privileged helper status from the background poller.
    HelperStatus(HelperStatus),
    /// An install/uninstall elevation attempt finished.
    HelperOpDone {
        install: bool,
        ok: bool,
        message: String,
    },
}

pub struct AppOptions {
    pub screenshot_dir: Option<PathBuf>,
    pub demo: Option<PathBuf>,
    pub minimized: bool,
    /// Single-instance lock; kept alive for the lifetime of the app.
    pub instance: Option<InstanceGuard>,
    /// Listener for "second instance started" signals.
    pub signal: Option<SignalListener>,
}

impl Default for AppOptions {
    fn default() -> Self {
        AppOptions {
            screenshot_dir: None,
            demo: None,
            minimized: false,
            instance: None,
            signal: None,
        }
    }
}

pub struct App {
    pub paths: Paths,
    pub store: Arc<Store>,
    pub engine: Arc<Engine>,
    pub page: Page,
    pub page_state: PageState,
    pub settings: AppSettings,
    pub profiles: Vec<Profile>,
    pub actions: Vec<AppAction>,
    pub toasts: Vec<ToastItem>,
    pub theme: Arc<Theme>,
    pub dark: bool,
    pub now_ms: i64,
    pub options: AppOptions,
    pub output_tx: Sender<ShellEvent>,
    pub output_rx: Receiver<ShellEvent>,
    pub last_profile_rev: u64,
    pub last_notice_seq: u64,
    pub last_conn_state: bool,
    pub last_engine_running: bool,
    pub last_tray_running: Option<bool>,
    pub last_tray_mode: Option<CoreMode>,
    pub proxy_applied: bool,
    /// Last reconciled autostart entry: `(auto_launch, silent_launch)`.
    pub last_autostart: Option<(bool, bool)>,
    /// Subscription auto-update scheduler (URL profiles due for refresh).
    pub auto_update: AutoUpdateScheduler,
    /// Last scheduler poll timestamp (ms); 0 = not polled yet.
    pub last_auto_update_check: i64,
    /// Latest privileged helper (TUN) status.
    pub helper: HelperStatus,
    /// True while an install/uninstall elevation command is running.
    pub helper_busy: bool,
    /// When a running direct core was asked to restart through the now-usable
    /// helper (see [`App::sync_helper_transition`]). Cleared once the new core
    /// is helper-managed, the helper goes away, or the attempt times out, so a
    /// single switch is issued even while the restart is in flight.
    pub helper_switch_pending: Option<Instant>,
    pub icon: Option<egui::TextureHandle>,
    pub tray_icon: Option<Vec<u8>>,
    pub tray: Option<TrayHandle>,
    pub tray_rx: Option<Receiver<TrayEvent>>,
    pub rt: Option<Arc<tokio::runtime::Runtime>>,
    pub frame: u64,
    pub frame_time: f64,
    pub hidden: bool,
    /// True when running on winit's native Wayland backend (which cannot hide,
    /// unminimize or focus windows). See [`native_wayland_backend`].
    pub wayland: bool,
    pub quitting: bool,
    pub startup_done: bool,
    // Automation (`--screenshot` / `--demo`)
    pub automation: Option<Automation>,
    pub pending_shot: Option<String>,
    pub synth: Option<EngineSnapshot>,
    /// Interactive QA hook (`FLCLASH_RS_CAPTURE_DIR`): when set, the app polls
    /// `<dir>/request` and saves an in-app screenshot named by its contents
    /// into `<dir>`. Lets external tools (xdotool) capture arbitrary states.
    pub capture_dir: Option<PathBuf>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: Paths,
        store: Arc<Store>,
        engine: Arc<Engine>,
        options: AppOptions,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        theme::install_fonts(ctx);
        let settings = store.load_settings().unwrap_or_default();
        let profiles = store.list_profiles().unwrap_or_default();
        let dark = match settings.theme_mode {
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
            ThemeMode::System => ctx
                .system_theme()
                .map(|t| t == egui::Theme::Dark)
                .unwrap_or(true),
        };
        let theme = Arc::new(Theme::build(
            settings.primary_color,
            settings.color_style,
            dark,
            settings.pure_black,
        ));
        theme.set(ctx);

        let icon = load_icon_texture(ctx, &paths);
        let tray_icon = paths.icon_png().and_then(|p| std::fs::read(p).ok());

        // Tray integration (best-effort; may be None in headless environments).
        let (tray_tx, tray_rx) = std::sync::mpsc::channel();
        let initial_tray = TrayState {
            running: engine.snapshot().engine.is_running(),
            mode: settings.mode,
            tooltip: tr(settings.locale, "FlClash RS · 已停止", "FlClash RS · Stopped").to_string(),
            icon_png: tray_icon.clone(),
        };
        let tray = tray::spawn_tray(tray_tx.clone(), initial_tray);

        // Background runtime for profile fetch/validation tasks.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("flclash-gui-task")
            .enable_all()
            .build()
            .ok()
            .map(Arc::new);

        let automation = build_automation(&options);
        let capture_dir = std::env::var_os("FLCLASH_RS_CAPTURE_DIR").map(PathBuf::from);

        let (output_tx, output_rx) = std::sync::mpsc::channel();
        // Privileged helper status is produced off the UI thread (it may ping
        // the helper socket): poll every 2s and forward updates as events.
        let initial_helper = helper::status();
        {
            let helper_tx = output_tx.clone();
            let _ = std::thread::Builder::new()
                .name("flclash-helper-poll".to_string())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(2));
                    let status = helper::status();
                    if helper_tx.send(ShellEvent::HelperStatus(status)).is_err() {
                        break;
                    }
                });
        }
        let init_snapshot = engine.snapshot();
        let hidden = options.minimized && automation.is_none();
        App {
            paths,
            store,
            engine,
            page: Page::Dashboard,
            page_state: PageState::default(),
            settings,
            profiles,
            actions: Vec::new(),
            toasts: Vec::new(),
            theme,
            dark,
            now_ms: now_millis(),
            options,
            output_tx,
            output_rx,
            last_profile_rev: init_snapshot.profile_rev,
            last_notice_seq: init_snapshot
                .notices
                .back()
                .map(|n| n.seq)
                .unwrap_or(0),
            last_conn_state: init_snapshot.connected,
            last_engine_running: init_snapshot.engine.is_running(),
            last_tray_running: None,
            last_tray_mode: None,
            proxy_applied: false,
            last_autostart: None,
            auto_update: AutoUpdateScheduler::new(),
            last_auto_update_check: 0,
            helper: initial_helper,
            helper_busy: false,
            helper_switch_pending: None,
            icon,
            tray_icon,
            tray,
            tray_rx: Some(tray_rx),
            rt,
            frame: 0,
            frame_time: 0.0,
            hidden,
            wayland: native_wayland_backend(),
            quitting: false,
            startup_done: false,
            automation,
            pending_shot: None,
            synth: None,
            capture_dir,
        }
    }

    // ------------------------------------------------------------------ helpers

    fn tr(&self, zh: &'static str, en: &'static str) -> &'static str {
        tr(self.settings.locale, zh, en)
    }

    pub fn reload_profiles(&mut self) {
        if let Ok(list) = self.store.list_profiles() {
            self.profiles = list;
        }
    }

    /// Apply + start the profile that "connect" should use. Prefers the
    /// selected profile and falls back to the first stored one, so connecting
    /// never starts a profile-less core. Returns `false` when there is nothing
    /// to apply; callers decide whether to toast or route to the profiles page.
    fn start_engine_action(&mut self) -> bool {
        let Some(id) = resolve_start_profile(self.settings.current_profile_id, &self.profiles) else {
            return false;
        };
        if self.settings.current_profile_id != Some(id) {
            self.settings.current_profile_id = Some(id);
            self.persist_settings();
        }
        self.engine.apply_profile(id, true);
        true
    }

    fn reload_settings(&mut self) {
        if let Ok(s) = self.store.load_settings() {
            self.settings = s;
        }
    }

    fn persist_settings(&mut self) {
        if let Err(e) = self.store.save_settings(&self.settings) {
            self.push_toast(
                format!("{}: {e}", self.tr("保存设置失败", "Failed to save settings")),
                NoticeLevel::Error,
            );
        }
    }

    fn push_toast(&mut self, text: impl Into<String>, level: NoticeLevel) {
        let created = self.frame_time;
        self.toasts.push(ToastItem {
            text: text.into(),
            level,
            created,
        });
    }

    /// Snapshot used for rendering (synthetic fixture while a demo is active,
    /// otherwise the live engine snapshot).
    fn active_snapshot(&self) -> EngineSnapshot {
        match &self.synth {
            Some(s) => s.clone(),
            None => (*self.engine.snapshot()).clone(),
        }
    }

    fn set_synth(&mut self, snap: Option<EngineSnapshot>) {
        // The synthetic fixture is held by the shell itself; `active_snapshot`
        // prefers it over the live engine snapshot, so the engine needs no
        // override hook. While a fixture is active the engine is put into
        // passive mode so page-initiated / demo RPCs never spawn a real core.
        self.engine.set_passive(snap.is_some());
        self.synth = snap;
    }

    fn mutate_synth(&mut self, f: impl FnOnce(&mut EngineSnapshot)) {
        if let Some(s) = &mut self.synth {
            f(s);
        }
    }

    fn effective_dark(&self, ctx: &Context) -> bool {
        match self.settings.theme_mode {
            ThemeMode::Light => false,
            ThemeMode::Dark => true,
            ThemeMode::System => ctx
                .system_theme()
                .map(|t| t == egui::Theme::Dark)
                .unwrap_or(true),
        }
    }

    fn sync_theme(&mut self, ctx: &Context) {
        let dark = self.effective_dark(ctx);
        let t = &self.theme;
        if t.seed != self.settings.primary_color
            || t.style != self.settings.color_style
            || t.dark != dark
            || t.pure_black != self.settings.pure_black
        {
            self.dark = dark;
            self.theme = Arc::new(Theme::build(
                self.settings.primary_color,
                self.settings.color_style,
                dark,
                self.settings.pure_black,
            ));
            self.theme.set(ctx);
        }
    }

    fn spawn<F>(&self, ctx: &Context, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        match &self.rt {
            Some(rt) => {
                let _ = rt.spawn(fut);
            }
            None => eprintln!("[flclash-rs] background runtime unavailable; task dropped"),
        }
        ctx.request_repaint();
    }

    fn user_agents(&self) -> Vec<String> {
        Vec::new()
    }

    // ------------------------------------------------------------- event drains

    fn drain_events(&mut self, ctx: &Context) {
        let mut events = Vec::new();
        while let Ok(ev) = self.output_rx.try_recv() {
            events.push(ev);
        }
        for ev in events {
            match ev {
                ShellEvent::ReloadProfiles => self.reload_profiles(),
                ShellEvent::ReloadSettings => self.reload_settings(),
                ShellEvent::Reapply => self.engine.reapply(),
                ShellEvent::SetCurrentProfile(id) => {
                    self.settings.current_profile_id = Some(id);
                    self.persist_settings();
                    self.reload_profiles();
                    self.engine.apply_profile(id, true);
                }
                ShellEvent::Toast { text, level } => self.push_toast(text, level),
                ShellEvent::ProfileSaveFailed {
                    id,
                    content,
                    error,
                } => {
                    // Keep the user's edited YAML: reopen the editor on the
                    // Profiles page with the error shown inline.
                    self.page = Page::Profiles;
                    self.reload_profiles();
                    self.page_state.profiles.reopen_editor_with_error(
                        &self.paths,
                        &self.profiles,
                        id,
                        content,
                        error,
                    );
                }
                ShellEvent::AutoUpdateDone { id, ok, error } => {
                    self.auto_update.complete(id, ok, now_secs());
                    if ok {
                        self.reload_profiles();
                        if self.settings.current_profile_id == Some(id) {
                            self.engine.reapply();
                        }
                        self.push_toast(
                            self.tr("订阅已自动更新", "Subscription auto-updated").to_string(),
                            NoticeLevel::Success,
                        );
                    } else {
                        self.push_toast(
                            format!(
                                "{}: {error}",
                                self.tr("订阅自动更新失败", "Subscription auto-update failed")
                            ),
                            NoticeLevel::Warning,
                        );
                    }
                }
                ShellEvent::HelperStatus(status) => self.helper = status,
                ShellEvent::HelperOpDone {
                    install,
                    ok,
                    message,
                } => {
                    self.helper_busy = false;
                    // Refresh the status so `sync_helper_transition` (which runs
                    // later in the same tick) decides whether a running direct
                    // core should restart through the now-usable helper. The
                    // restart itself is state-based there rather than being
                    // duplicated here, so an install that finishes before the
                    // engine reaches `Running` is still picked up afterwards.
                    self.helper = helper::status();
                    eprintln!(
                        "[flclash-rs] privileged helper install={install} ok={ok}: {}",
                        message.replace('\n', " | ")
                    );
                    if ok {
                        let text = if install && !self.helper.can_use() {
                            self.tr(
                                "特权服务已安装，服务尚未就绪；就绪后会自动切换内核",
                                "Privileged helper installed; the core will switch to it once it is ready",
                            )
                        } else if install {
                            self.tr("特权服务已安装", "Privileged helper installed")
                        } else {
                            self.tr("特权服务已卸载", "Privileged helper uninstalled")
                        };
                        let level = if install && !self.helper.can_use() {
                            NoticeLevel::Warning
                        } else {
                            NoticeLevel::Success
                        };
                        self.push_toast(text.to_string(), level);
                    } else {
                        self.push_toast(
                            format!(
                                "{}: {message}",
                                self.tr(
                                    "特权服务操作失败",
                                    "Privileged helper operation failed"
                                )
                            ),
                            NoticeLevel::Error,
                        );
                    }
                }
            }
        }
        self.drain_tray_events(ctx);
    }

    /// Install or uninstall the privileged helper through the elevation helper
    /// (pkexec, falling back to sudo) on a blocking worker thread. The result
    /// comes back as [`ShellEvent::HelperOpDone`].
    fn start_helper_op(&mut self, ctx: &Context, install: bool) {
        if self.helper_busy {
            return;
        }
        self.helper_busy = true;
        let lang = self.settings.locale;
        let tx = self.output_tx.clone();
        let ctx2 = ctx.clone();
        let missing = tr(
            lang,
            "未找到 flclash-rs-helper 可执行文件，请确认已安装发布包",
            "flclash-rs-helper was not found; make sure the release package is installed",
        )
        .to_string();
        self.spawn(ctx, async move {
            let outcome = tokio::task::spawn_blocking(move || {
                let outcome = match helper::discover_helper_bin() {
                    Some(bin) if install => helper::install(&bin),
                    Some(bin) => helper::uninstall(&bin),
                    None => Err(missing),
                };
                // `systemctl enable --now` returns once the unit is started;
                // the daemon still has to bind its socket. Wait briefly so the
                // status reported alongside the result (and the core respawn
                // decision) is not racing the service start/stop.
                if outcome.is_ok() {
                    for _ in 0..40 {
                        let running = helper::status().can_use();
                        if running == install {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                }
                match &outcome {
                    Ok(message) => eprintln!(
                        "[flclash-rs] privileged helper install={install} command succeeded: {}",
                        message.replace('\n', " | ")
                    ),
                    Err(message) => eprintln!(
                        "[flclash-rs] privileged helper install={install} command failed: {}",
                        message.replace('\n', " | ")
                    ),
                }
                outcome
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            let (ok, message) = match outcome {
                Ok(message) => (true, message),
                Err(message) => (false, message),
            };
            let _ = tx.send(ShellEvent::HelperOpDone {
                install,
                ok,
                message,
            });
            ctx2.request_repaint();
        });
    }

    /// Drive subscription auto-updates: poll the scheduler on a short tick and
    /// refresh due URL profiles on the background runtime. Skipped while a
    /// synthetic demo fixture is shown or a scripted `--demo` run is active so
    /// screenshots stay deterministic.
    fn tick_auto_update(&mut self, ctx: &Context) {
        if self.synth.is_some() || self.automation.is_some() {
            return;
        }
        const CHECK_INTERVAL_MS: i64 = 5_000;
        if self.last_auto_update_check != 0
            && self.now_ms.saturating_sub(self.last_auto_update_check) < CHECK_INTERVAL_MS
        {
            return;
        }
        self.last_auto_update_check = self.now_ms;
        let now = self.now_ms / 1_000;
        let due = self.auto_update.poll(&self.profiles, now);
        self.auto_update.retain_profiles(&self.profiles);
        if due.is_empty() {
            return;
        }
        let api = self.engine.api();
        let paths = self.paths.clone();
        let store = self.store.clone();
        let tx = self.output_tx.clone();
        let ua = self.user_agents();
        for id in due {
            let api = api.clone();
            let paths = paths.clone();
            let store = store.clone();
            let tx = tx.clone();
            let ua = ua.clone();
            let ctx2 = ctx.clone();
            self.spawn(ctx, async move {
                let outcome =
                    profile::refresh_url_profile(api.as_ref(), &paths, &store, id, &ua).await;
                let (ok, error) = match outcome {
                    Ok(_) => (true, String::new()),
                    Err(e) => (false, e.to_string()),
                };
                let _ = tx.send(ShellEvent::AutoUpdateDone { id, ok, error });
                ctx2.request_repaint();
            });
        }
    }

    fn drain_tray_events(&mut self, ctx: &Context) {
        let Some(rx) = &self.tray_rx else { return };
        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        for ev in events {
            match ev {
                TrayEvent::Show => self.show_window(ctx),
                TrayEvent::ToggleEngine => {
                    let running = self.engine.snapshot().engine.is_running();
                    if running {
                        self.perform_action(ctx, AppAction::StopEngine);
                    } else {
                        self.perform_action(ctx, AppAction::StartEngine);
                    }
                }
                TrayEvent::SetMode(mode) => {
                    self.settings.mode = mode;
                    self.persist_settings();
                    self.engine.set_mode(mode);
                    self.mutate_synth(|s| {
                        if let Some(g) = &mut s.general {
                            g.mode = mode;
                        }
                    });
                }
                TrayEvent::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn poll_signals(&mut self, ctx: &Context) {
        let fired = self
            .options
            .signal
            .as_ref()
            .map(|s| s.poll())
            .unwrap_or(false);
        if fired {
            self.show_window(ctx);
        }
    }

    fn show_window(&mut self, ctx: &Context) {
        let was_hidden = self.hidden;
        self.hidden = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if self.wayland {
            // Wayland has no client request that unminimizes, raises, or focuses a window:
            // winit's set_visible/focus_window are no-ops there. Requesting user attention
            // goes through xdg_activation; the compositor cannot verify the token's serial,
            // so GNOME treats it as "window is ready" and shows a notification whose click
            // activates (and unminimizes) the window.
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
            if was_hidden {
                eprintln!(
                    "[flclash-rs] show request on native Wayland cannot unminimize the window; requested user attention (click the notification or use the taskbar to restore it)"
                );
            }
        }
        ctx.request_repaint();
    }

    fn update_tray(&mut self, running: bool) {
        let mode = self.settings.mode;
        if self.last_tray_running == Some(running) && self.last_tray_mode == Some(mode) {
            return;
        }
        self.last_tray_running = Some(running);
        self.last_tray_mode = Some(mode);
        let Some(tray) = &self.tray else { return };
        let tooltip = match (running, self.settings.locale) {
            (true, Lang::Zh) => "FlClash RS · 运行中".to_string(),
            (true, Lang::En) => "FlClash RS · Running".to_string(),
            (false, Lang::Zh) => "FlClash RS · 已停止".to_string(),
            (false, Lang::En) => "FlClash RS · Stopped".to_string(),
        };
        tray.update(TrayState {
            running,
            mode,
            tooltip,
            icon_png: self.tray_icon.clone(),
        });
    }

    /// Sync live engine state: profile revisions, notices → toasts, engine
    /// running transitions → system proxy / tray.
    fn sync_live_state(&mut self, ctx: &Context) {
        if self.synth.is_some() {
            return;
        }
        let snap = self.engine.snapshot();

        if snap.profile_rev != self.last_profile_rev {
            self.last_profile_rev = snap.profile_rev;
            self.reload_profiles();
        }

        let mut new_notices: Vec<Notice> = Vec::new();
        for n in snap.notices.iter() {
            if n.seq > self.last_notice_seq {
                new_notices.push(n.clone());
            }
        }
        if let Some(last) = snap.notices.back() {
            if last.seq > self.last_notice_seq {
                self.last_notice_seq = last.seq;
            }
        }
        for n in new_notices {
            self.push_toast(n.text, n.level);
        }

        let running = snap.engine.is_running();
        if running != self.last_engine_running {
            self.last_engine_running = running;
            if running {
                if self.settings.system_proxy && !self.proxy_applied {
                    match system_proxy::enable(&self.paths, "127.0.0.1", self.settings.mixed_port) {
                        Ok(()) => self.proxy_applied = true,
                        Err(e) => self.push_toast(
                            format!(
                                "{}: {e}",
                                self.tr("设置系统代理失败", "Failed to enable system proxy")
                            ),
                            NoticeLevel::Error,
                        ),
                    }
                }
            } else if self.proxy_applied {
                let _ = system_proxy::disable(&self.paths);
                self.proxy_applied = false;
            }
            self.update_tray(running);
        }
        if self.last_tray_mode != Some(self.settings.mode) {
            self.update_tray(running);
        }
        if snap.connected != self.last_conn_state {
            self.last_conn_state = snap.connected;
        }
        let _ = ctx;
    }

    /// Keep the running core in sync with the privileged helper's readiness.
    ///
    /// The helper can become usable while a directly spawned core is already
    /// running: installed from a terminal, a systemd service that finished
    /// starting after the engine did, or an in-app install whose completion
    /// arrives before the engine reaches `Running`. The switch is therefore
    /// level triggered from observed state (usable helper + running engine +
    /// direct core) instead of a one-shot `false -> true` edge: the outcome is
    /// the same regardless of the order in which the helper and the engine
    /// become ready. The pending marker keeps a single restart in flight.
    fn sync_helper_transition(&mut self, ctx: &Context) {
        if self.synth.is_some() {
            return;
        }
        let usable = self.helper.can_use();
        if let Some(since) = self.helper_switch_pending {
            let snap = self.engine.snapshot();
            let finished = snap.core_via_helper
                || !usable
                || since.elapsed() >= HELPER_SWITCH_TIMEOUT;
            if finished {
                self.helper_switch_pending = None;
            }
        }
        if self.helper_switch_pending.is_some() {
            return;
        }
        let snap = self.engine.snapshot();
        if helper_switch_action(usable, snap.engine.is_running(), snap.core_via_helper)
            != HelperSwitch::ToHelper
        {
            return;
        }
        if !helper::address_supported(&self.paths.socket_path) {
            // The listener socket cannot be served by the helper (e.g. the
            // data-dir fallback without XDG_RUNTIME_DIR): a direct core is the
            // only option here, so leave it alone instead of restart-looping.
            return;
        }
        let Some(id) = self.settings.current_profile_id else {
            return;
        };
        eprintln!(
            "[flclash-rs] privileged helper is usable while a directly started core is running; restarting the core through it"
        );
        self.helper_switch_pending = Some(Instant::now());
        self.engine.disconnect();
        self.engine.apply_profile(id, true);
        self.push_toast(
            self.tr(
                "特权服务已就绪，正在经特权服务重启内核",
                "Privileged helper ready; restarting the core through it",
            )
            .to_string(),
            NoticeLevel::Info,
        );
        ctx.request_repaint();
    }

    /// Reconcile the desktop autostart entry with settings (`auto_launch` /
    /// `silent_launch`). Runs on changes only; skipped in automation runs so
    /// tests never touch the real `~/.config/autostart`.
    fn sync_autostart(&mut self) {
        // Automation must not touch the real autostart directory, and a
        // `sudo`-launched root session must not write root's autostart entry
        // (autostart belongs to a normal-user run).
        if self.automation.is_some() || flclash_core::session::is_sudo_session() {
            return;
        }
        let desired = (self.settings.auto_launch, self.settings.silent_launch);
        if self.last_autostart == Some(desired) {
            return;
        }
        self.last_autostart = Some(desired);
        let result = if desired.0 {
            match std::env::current_exe() {
                Ok(exe) => autostart::enable(&self.paths, &exe, desired.1),
                Err(e) => Err(flclash_core::error::CoreError::other(format!(
                    "cannot resolve executable: {e}"
                ))),
            }
        } else {
            autostart::disable()
        };
        if let Err(e) = result {
            eprintln!("[flclash-rs] autostart sync failed: {e}");
        }
    }

    fn first_tick(&mut self, ctx: &Context) {
        if self.startup_done {
            return;
        }
        self.startup_done = true;
        if self.automation.is_some() {
            return;
        }
        // Started hidden: eframe maps the root window after its first painted
        // frame even when created with `with_visible(false)`, so hide it again
        // (or minimize it on native Wayland) on the first tick. Without a
        // working tray, show the window instead.
        if self.options.minimized {
            match startup_visibility(self.tray.is_some(), self.wayland) {
                StartupVisibility::Show => self.show_window(ctx),
                StartupVisibility::Hide => {
                    self.hidden = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    eprintln!("[flclash-rs] started minimized to tray");
                }
                StartupVisibility::Minimize => {
                    self.hidden = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    eprintln!(
                        "[flclash-rs] started minimized (native Wayland: restore from the taskbar)"
                    );
                }
            }
        }
        if self.settings.auto_run {
            // Apply the selected profile (falling back to the first stored
            // one); never auto-connect a profile-less core.
            let _ = self.start_engine_action();
        } else {
            // Auto-run is off: stay idle. The core is connected on demand
            // (profile tasks, validation, or starting the engine).
        }
    }

    // ------------------------------------------------------------ action dispatch

    fn handle_actions(&mut self, ctx: &Context) {
        let actions = std::mem::take(&mut self.actions);
        for action in actions {
            self.perform_action(ctx, action);
        }
    }

    fn perform_action(&mut self, ctx: &Context, action: AppAction) {
        let lang = self.settings.locale;
        match action {
            AppAction::SwitchPage(page) => self.page = page,
            AppAction::StartEngine => {
                if !self.start_engine_action() {
                    self.push_toast(
                        self.tr(
                            "请先在配置页选择或导入配置文件",
                            "Select or import a profile first",
                        ),
                        NoticeLevel::Warning,
                    );
                    self.page = Page::Profiles;
                }
            }
            AppAction::StopEngine => {
                self.engine.stop_engine();
            }
            AppAction::ApplyProfile(id) => {
                self.settings.current_profile_id = Some(id);
                self.persist_settings();
                self.reload_profiles();
                self.engine.apply_profile(id, true);
            }
            AppAction::RefreshProfile(id) => {
                let api = self.engine.api();
                let paths = self.paths.clone();
                let store = self.store.clone();
                let tx = self.output_tx.clone();
                let ctx2 = ctx.clone();
                let ua = self.user_agents();
                let lang2 = lang;
                let is_current = self.settings.current_profile_id == Some(id);
                self.spawn(ctx, async move {
                    match profile::refresh_url_profile(api.as_ref(), &paths, &store, id, &ua).await
                    {
                        Ok(_) => {
                            let _ = tx.send(ShellEvent::ReloadProfiles);
                            if is_current {
                                let _ = tx.send(ShellEvent::Reapply);
                            }
                            let _ = tx.send(ShellEvent::Toast {
                                text: tr(lang2, "订阅已更新", "Subscription updated").to_string(),
                                level: NoticeLevel::Success,
                            });
                        }
                        Err(e) => {
                            let _ = tx.send(ShellEvent::Toast {
                                text: format!(
                                    "{}: {e}",
                                    tr(lang2, "更新订阅失败", "Failed to refresh profile")
                                ),
                                level: NoticeLevel::Error,
                            });
                        }
                    }
                    let _ = tx.send(ShellEvent::ReloadProfiles);
                    ctx2.request_repaint();
                });
            }
            AppAction::DeleteProfile(id) => {
                let is_current = self.settings.current_profile_id == Some(id);
                if is_current {
                    self.engine.stop_engine();
                }
                match self.store.delete_profile(id) {
                    Ok(()) => {
                        let _ = std::fs::remove_file(self.paths.profile_file(id));
                        if is_current {
                            let _ = std::fs::remove_file(&self.paths.config_path);
                            self.settings.current_profile_id = None;
                            self.persist_settings();
                        }
                        self.reload_profiles();
                        self.push_toast(
                            self.tr("已删除配置", "Profile deleted"),
                            NoticeLevel::Success,
                        );
                    }
                    Err(e) => self.push_toast(
                        format!(
                            "{}: {e}",
                            self.tr("删除配置失败", "Failed to delete profile")
                        ),
                        NoticeLevel::Error,
                    ),
                }
            }
            AppAction::AddProfileUrl { label, url } => {
                let api = self.engine.api();
                let paths = self.paths.clone();
                let store = self.store.clone();
                let tx = self.output_tx.clone();
                let ctx2 = ctx.clone();
                let ua = self.user_agents();
                let label = if label.trim().is_empty() {
                    "Subscription".to_string()
                } else {
                    label
                };
                self.spawn(ctx, async move {
                    match profile::add_url_profile(api.as_ref(), &paths, &store, &label, &url, &ua)
                        .await
                    {
                        Ok(p) => {
                            let _ = tx.send(ShellEvent::ReloadProfiles);
                            let _ = tx.send(ShellEvent::Toast {
                                text: tr(lang, "订阅已添加", "Subscription added").to_string(),
                                level: NoticeLevel::Success,
                            });
                            let _ = tx.send(ShellEvent::SetCurrentProfile(p.id));
                        }
                        Err(e) => {
                            let _ = tx.send(ShellEvent::Toast {
                                text: format!(
                                    "{}: {e}",
                                    tr(lang, "添加订阅失败", "Failed to add subscription")
                                ),
                                level: NoticeLevel::Error,
                            });
                        }
                    }
                    let _ = tx.send(ShellEvent::ReloadProfiles);
                    ctx2.request_repaint();
                });
            }
            AppAction::AddProfileFile { label, path } => {
                let api = self.engine.api();
                let paths = self.paths.clone();
                let store = self.store.clone();
                let tx = self.output_tx.clone();
                let ctx2 = ctx.clone();
                let label = if label.trim().is_empty() {
                    std::path::Path::new(&path)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Profile")
                        .to_string()
                } else {
                    label
                };
                self.spawn(ctx, async move {
                    match tokio::fs::read(&path).await {
                        Ok(bytes) => {
                            match profile::add_file_profile(api.as_ref(), &paths, &store, &label, bytes)
                                .await
                            {
                                Ok(p) => {
                                    let _ = tx.send(ShellEvent::ReloadProfiles);
                                    let _ = tx.send(ShellEvent::Toast {
                                        text: tr(lang, "配置已导入", "Profile imported").to_string(),
                                        level: NoticeLevel::Success,
                                    });
                                    let _ = tx.send(ShellEvent::SetCurrentProfile(p.id));
                                }
                                Err(e) => {
                                    let _ = tx.send(ShellEvent::Toast {
                                        text: format!(
                                            "{}: {e}",
                                            tr(lang, "导入配置失败", "Failed to import profile")
                                        ),
                                        level: NoticeLevel::Error,
                                    });
                                }
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(ShellEvent::Toast {
                                text: format!(
                                    "{}: {e}",
                                    tr(lang, "读取文件失败", "Failed to read file")
                                ),
                                level: NoticeLevel::Error,
                            });
                        }
                    }
                    let _ = tx.send(ShellEvent::ReloadProfiles);
                    ctx2.request_repaint();
                });
            }
            AppAction::AddProfileCustom { label, content } => {
                let api = self.engine.api();
                let paths = self.paths.clone();
                let store = self.store.clone();
                let tx = self.output_tx.clone();
                let ctx2 = ctx.clone();
                let label = if label.trim().is_empty() {
                    tr(lang, "自定义配置", "Custom profile").to_string()
                } else {
                    label
                };
                self.spawn(ctx, async move {
                    match profile::add_custom_profile(api.as_ref(), &paths, &store, &label, &content)
                        .await
                    {
                        Ok(p) => {
                            let _ = tx.send(ShellEvent::ReloadProfiles);
                            let _ = tx.send(ShellEvent::Toast {
                                text: tr(lang, "配置已创建", "Profile created").to_string(),
                                level: NoticeLevel::Success,
                            });
                            let _ = tx.send(ShellEvent::SetCurrentProfile(p.id));
                        }
                        Err(e) => {
                            let _ = tx.send(ShellEvent::Toast {
                                text: format!(
                                    "{}: {e}",
                                    tr(lang, "创建配置失败", "Failed to create profile")
                                ),
                                level: NoticeLevel::Error,
                            });
                        }
                    }
                    let _ = tx.send(ShellEvent::ReloadProfiles);
                    ctx2.request_repaint();
                });
            }
            AppAction::SaveProfileContent { id, content } => {
                let api = self.engine.api();
                let paths = self.paths.clone();
                let store = self.store.clone();
                let tx = self.output_tx.clone();
                let ctx2 = ctx.clone();
                let is_current = self.settings.current_profile_id == Some(id);
                self.spawn(ctx, async move {
                    match profile::save_profile_content(api.as_ref(), &paths, &store, id, &content)
                        .await
                    {
                        Ok(_) => {
                            let _ = tx.send(ShellEvent::ReloadProfiles);
                            if is_current {
                                let _ = tx.send(ShellEvent::Reapply);
                            }
                            let _ = tx.send(ShellEvent::Toast {
                                text: tr(lang, "配置已保存", "Profile saved").to_string(),
                                level: NoticeLevel::Success,
                            });
                        }
                        Err(e) => {
                            // Re-open the editor with the user's content and the
                            // error inline instead of losing the edit to a toast.
                            let _ = tx.send(ShellEvent::ProfileSaveFailed {
                                id,
                                content: content.clone(),
                                error: e.to_string(),
                            });
                        }
                    }
                    let _ = tx.send(ShellEvent::ReloadProfiles);
                    ctx2.request_repaint();
                });
            }
            AppAction::SettingsChanged { apply } => {
                self.persist_settings();
                if apply {
                    self.engine.reapply();
                }
            }
            AppAction::SetSystemProxy(on) => {
                if on {
                    if !system_proxy::is_supported() {
                        self.settings.system_proxy = false;
                        self.persist_settings();
                        self.push_toast(
                            self.tr(
                                "当前桌面环境不支持自动设置系统代理",
                                "System proxy is not supported on this desktop",
                            ),
                            NoticeLevel::Warning,
                        );
                    } else {
                        match system_proxy::enable(
                            &self.paths,
                            "127.0.0.1",
                            self.settings.mixed_port,
                        ) {
                            Ok(()) => {
                                self.settings.system_proxy = true;
                                self.proxy_applied = true;
                                self.persist_settings();
                                self.push_toast(
                                    self.tr("系统代理已开启", "System proxy enabled"),
                                    NoticeLevel::Success,
                                );
                            }
                            Err(e) => {
                                self.settings.system_proxy = false;
                                self.persist_settings();
                                self.push_toast(
                                    format!(
                                        "{}: {e}",
                                        self.tr("设置系统代理失败", "Failed to enable system proxy")
                                    ),
                                    NoticeLevel::Error,
                                );
                            }
                        }
                    }
                } else {
                    match system_proxy::disable(&self.paths) {
                        Ok(()) => {
                            self.settings.system_proxy = false;
                            self.proxy_applied = false;
                            self.persist_settings();
                            self.push_toast(
                                self.tr("系统代理已关闭", "System proxy disabled"),
                                NoticeLevel::Success,
                            );
                        }
                        Err(e) => {
                            self.push_toast(
                                format!(
                                    "{}: {e}",
                                    self.tr("关闭系统代理失败", "Failed to disable system proxy")
                                ),
                                NoticeLevel::Error,
                            );
                        }
                    }
                }
            }
            AppAction::SetAutostart(on) => {
                if flclash_core::session::is_sudo_session() {
                    self.push_toast(
                        self.tr(
                            "通过 sudo 运行时不会修改开机自启动；请以普通用户运行后设置",
                            "Autostart is not changed when running via sudo; run as your normal user to change it",
                        ),
                        NoticeLevel::Warning,
                    );
                } else {
                    let result = if on {
                        match std::env::current_exe() {
                            Ok(exe) => {
                                autostart::enable(&self.paths, &exe, self.settings.silent_launch)
                            }
                            Err(e) => Err(flclash_core::error::CoreError::other(format!(
                                "cannot resolve executable: {e}"
                            ))),
                        }
                    } else {
                        autostart::disable()
                    };
                    match result {
                        Ok(()) => {
                            self.settings.auto_launch = on;
                            self.last_autostart = Some((on, self.settings.silent_launch));
                            self.persist_settings();
                            self.push_toast(
                                if on {
                                    self.tr("已开启开机自启动", "Autostart enabled")
                                } else {
                                    self.tr("已关闭开机自启动", "Autostart disabled")
                                },
                                NoticeLevel::Success,
                            );
                        }
                        Err(e) => {
                            self.push_toast(
                                format!(
                                    "{}: {e}",
                                    self.tr("设置开机自启动失败", "Failed to update autostart")
                                ),
                                NoticeLevel::Error,
                            );
                        }
                    }
                }
            }
            AppAction::UpdateGeo(kind) => {
                self.engine.update_geo(&kind);
                self.push_toast(
                    format!("{} {kind}…", self.tr("正在更新", "Updating")),
                    NoticeLevel::Info,
                );
            }
            AppAction::OpenUrl(url) => {
                if let Err(e) = open::that(&url) {
                    self.push_toast(
                        format!("{}: {e}", self.tr("无法打开链接", "Failed to open URL")),
                        NoticeLevel::Error,
                    );
                }
            }
            AppAction::InstallHelper => self.start_helper_op(ctx, true),
            AppAction::UninstallHelper => self.start_helper_op(ctx, false),
            AppAction::Toast { text, level } => self.push_toast(text, level),
            AppAction::Quit => {
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        ctx.request_repaint();
    }

    // ------------------------------------------------------------- automation

    fn tick_automation(&mut self, ctx: &Context) {
        if self.automation.is_none() {
            return;
        }
        let mut guard = 0u32;
        loop {
            guard += 1;
            if guard > 512 {
                break;
            }
            let Some(auto) = self.automation.as_ref() else { return };
            if auto.quit_issued {
                return;
            }
            match auto.state {
                AutoState::Ready => {}
                AutoState::WaitTime(deadline) => {
                    if Instant::now() < deadline {
                        return;
                    }
                    self.automation.as_mut().unwrap().advance();
                    continue;
                }
                AutoState::WaitCond(cond, deadline) => {
                    let snap = self.active_snapshot();
                    let ok = match cond {
                        WaitCond::Connected => snap.connected,
                        WaitCond::Running => snap.engine.is_running(),
                    };
                    if ok || Instant::now() >= deadline {
                        self.automation.as_mut().unwrap().advance();
                        continue;
                    }
                    return;
                }
                AutoState::WaitFrames(n) => {
                    if n <= 1 {
                        self.automation.as_mut().unwrap().advance();
                        continue;
                    }
                    self.automation.as_mut().unwrap().state = AutoState::WaitFrames(n - 1);
                    return;
                }
                AutoState::WaitShot { expected, deadline } => {
                    let done = self
                        .automation
                        .as_ref()
                        .map(|a| a.shots_done.load(std::sync::atomic::Ordering::SeqCst))
                        .unwrap_or(0);
                    if done >= expected {
                        self.automation.as_mut().unwrap().advance();
                        continue;
                    }
                    if Instant::now() >= deadline {
                        eprintln!(
                            "[demo] warning: screenshot did not complete before timeout ({done}/{expected})"
                        );
                        self.automation.as_mut().unwrap().advance();
                        continue;
                    }
                    return;
                }
            }
            let Some(step) = self.automation.as_ref().and_then(|a| a.current()).cloned() else {
                break;
            };
            // Returns `true` when the step leaves us waiting for later frames.
            let waiting = self.exec_demo_step(ctx, step);
            if waiting {
                return;
            }
            if let Some(auto) = self.automation.as_mut() {
                if auto.quit_issued {
                    return;
                }
                auto.advance();
            }
        }
        let finished = self
            .automation
            .as_ref()
            .map(|a| a.finished() && !a.quit_issued)
            .unwrap_or(false);
        if finished {
            if let Some(auto) = self.automation.as_mut() {
                auto.quit_issued = true;
            }
            eprintln!("[demo] script finished");
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Execute one demo step. Returns `true` if the automation must wait for a
    /// later frame (wait/screenshot steps set the wait state themselves).
    fn exec_demo_step(&mut self, ctx: &Context, step: DemoStep) -> bool {
        let synthetic = self.synth.is_some();
        match step {
            DemoStep::Synthetic => {
                let snap = demo::synthetic_snapshot(self.now_ms);
                self.set_synth(Some(snap));
                self.last_profile_rev = 0;
            }
            DemoStep::Live => {
                self.set_synth(None);
            }
            DemoStep::Page(page) => self.page = page,
            DemoStep::RequestsTab(name) => {
                let tab = if name.eq_ignore_ascii_case("dns") {
                    pages::requests::RequestsTab::Dns
                } else {
                    pages::requests::RequestsTab::Connections
                };
                self.page_state.requests.tab = tab;
                self.page = Page::Requests;
            }
            DemoStep::SettingsSection(name) => {
                self.page = Page::Settings;
                if let Some(section) = pages::settings::SettingsSection::from_name(&name) {
                    self.page_state.settings.section = section;
                }
            }
            DemoStep::EditProfile(id) => {
                let id = id.or(self.settings.current_profile_id);
                self.page_state.profiles.edit_id = id;
                self.page = Page::Profiles;
            }
            DemoStep::CloseDialogs => {
                self.page_state.profiles.close_dialogs();
            }
            DemoStep::DeleteProfile(id) => {
                self.page = Page::Profiles;
                let id = id
                    .or(self.settings.current_profile_id)
                    .or_else(|| self.profiles.first().map(|p| p.id));
                if let Some(id) = id {
                    self.page_state.profiles.ask_delete(id);
                }
            }
            DemoStep::AddProfile(kind) => {
                let tab = match kind.to_ascii_lowercase().as_str() {
                    "file" => pages::profiles::AddTab::File,
                    "custom" => pages::profiles::AddTab::Custom,
                    _ => pages::profiles::AddTab::Url,
                };
                self.page_state.profiles.add_tab = Some(tab);
                self.page = Page::Profiles;
            }
            DemoStep::ConnDetail(id) => {
                self.page = Page::Requests;
                self.page_state.requests.tab = pages::requests::RequestsTab::Connections;
                let id = match id {
                    Some(0) => None,
                    Some(id) => Some(id),
                    None => self.active_snapshot().connections.first().map(|c| c.id),
                };
                self.page_state.requests.selected_conn = id;
            }
            DemoStep::DnsDetail => {
                self.page = Page::Requests;
                self.page_state.requests.tab = pages::requests::RequestsTab::Dns;
                let id = match self.page_state.requests.selected_dns {
                    Some(_) => None,
                    None => self
                        .active_snapshot()
                        .dns_entries
                        .iter()
                        .next()
                        .map(|e| e.id),
                };
                self.page_state.requests.selected_dns = id;
            }
            DemoStep::ConfirmCloseAll(open) => {
                self.page = Page::Requests;
                self.page_state.requests.tab = pages::requests::RequestsTab::Connections;
                self.page_state.requests.confirm_close_all = open;
            }
            DemoStep::LogsPaused => {
                self.page = Page::Logs;
                self.page_state.logs.paused = true;
            }
            DemoStep::LogsCleared => {
                self.page = Page::Logs;
                self.page_state.logs.cleared_before = self.now_ms;
            }
            DemoStep::Locale(name) => {
                let lang = if name.eq_ignore_ascii_case("en") {
                    Lang::En
                } else {
                    Lang::Zh
                };
                self.settings.locale = lang;
                let _ = self.store.save_settings(&self.settings);
            }
            DemoStep::Theme(name) => {
                let mode = match name.to_ascii_lowercase().as_str() {
                    "light" => ThemeMode::Light,
                    "dark" => ThemeMode::Dark,
                    _ => ThemeMode::System,
                };
                self.settings.theme_mode = mode;
                let _ = self.store.save_settings(&self.settings);
            }
            DemoStep::Connect => {
                if synthetic {
                    self.mutate_synth(|s| {
                        s.connected = true;
                        s.core_running = true;
                        s.engine.state = EngineState::Running;
                        if s.engine.kind.is_none() {
                            s.engine.kind = Some("mixed".into());
                        }
                        if s.core.is_none() {
                            s.core = Some(CoreHello {
                                version: "1.0.0".into(),
                                platform: "linux x86_64".into(),
                                engine: "concord".into(),
                                protocol: 1,
                            });
                        }
                    });
                } else {
                    let _ = self.start_engine_action();
                }
            }
            DemoStep::Disconnect => {
                if synthetic {
                    self.mutate_synth(|s| {
                        s.connected = false;
                        s.core_running = false;
                        s.engine.state = EngineState::Created;
                        s.core = None;
                        s.connections.clear();
                        s.conn_stats = ConnectionStats::default();
                    });
                } else {
                    self.engine.disconnect();
                }
            }
            DemoStep::StartEngine => {
                if synthetic {
                    self.mutate_synth(|s| {
                        s.connected = true;
                        s.core_running = true;
                        s.engine.state = EngineState::Running;
                    });
                } else {
                    self.perform_action(ctx, AppAction::StartEngine);
                }
            }
            DemoStep::StopEngine => {
                if synthetic {
                    self.mutate_synth(|s| {
                        s.engine.state = EngineState::Configured;
                    });
                } else {
                    self.engine.stop_engine();
                }
            }
            DemoStep::ApplyProfile(id) => {
                let id = id.or(self.settings.current_profile_id);
                if let Some(id) = id {
                    if synthetic {
                        self.settings.current_profile_id = Some(id);
                        self.persist_settings();
                        self.reload_profiles();
                        self.mutate_synth(|s| {
                            s.profile_rev = s.profile_rev.saturating_add(1);
                        });
                    } else {
                        self.perform_action(ctx, AppAction::ApplyProfile(id));
                    }
                }
            }
            DemoStep::RefreshProfile(id) => {
                let id = id.or(self.settings.current_profile_id);
                if let Some(id) = id {
                    if synthetic {
                        let _ = self
                            .store
                            .update_profile(id, |p| p.last_update = now_secs());
                        self.reload_profiles();
                        self.mutate_synth(|s| {
                            s.profile_rev = s.profile_rev.saturating_add(1);
                        });
                        self.push_toast(
                            self.tr("订阅已更新", "Subscription updated"),
                            NoticeLevel::Success,
                        );
                    } else {
                        self.perform_action(ctx, AppAction::RefreshProfile(id));
                    }
                }
            }
            DemoStep::Mode(mode) => {
                self.settings.mode = mode;
                self.persist_settings();
                if synthetic {
                    self.mutate_synth(|s| {
                        if let Some(g) = &mut s.general {
                            g.mode = mode;
                        }
                    });
                } else {
                    self.engine.set_mode(mode);
                }
            }
            DemoStep::SelectProxy { group, proxy } => {
                if synthetic {
                    self.mutate_synth(|s| {
                        if let Some(g) = s.proxy_groups.groups.iter_mut().find(|g| g.name == group) {
                            g.now = Some(proxy.clone());
                        }
                        if let Some(gen) = &mut s.general {
                            gen.selections.insert(group.clone(), proxy.clone());
                        }
                    });
                } else {
                    self.engine.select_proxy(&group, &proxy);
                }
            }
            DemoStep::TestDelay(name) => {
                if synthetic {
                    let now = self.now_ms;
                    let phase = (self.frame + name.len() as u64) as i64;
                    self.mutate_synth(|s| {
                        let entry = s
                            .proxy_states
                            .entry(name.clone())
                            .or_insert_with(|| ProxyState {
                                name: name.clone(),
                                udp: true,
                                alive: true,
                                history: Vec::new(),
                            });
                        let base = entry
                            .history
                            .last()
                            .map(|r| if r.delay > 0 { r.delay } else { 64 })
                            .unwrap_or(64);
                        let delta = ((phase * 7 + 3) % 19) - 9;
                        entry.alive = true;
                        entry.history.push(DelayRecord {
                            time: now,
                            delay: (base + delta).clamp(12, 480),
                        });
                    });
                } else {
                    self.engine.test_delay(&name, None, None);
                }
            }
            DemoStep::Probe => {
                if synthetic {
                    let now = self.now_ms;
                    self.mutate_synth(|s| {
                        s.outbound_ip = Some(OutboundIpInfo {
                            ip: "203.0.113.42".into(),
                            url: "https://api.ip.sb/ip".into(),
                            delay_ms: 300 + ((now / 100) % 90),
                            chains: vec!["香港 01 · AnyTLS".into(), "节点选择".into()],
                        });
                        s.outbound_probing = false;
                        s.outbound_probe_error = None;
                    });
                } else {
                    self.engine.probe_outbound_ip(None);
                }
            }
            DemoStep::ProbeFail(reason) => {
                if synthetic {
                    let reason = reason.unwrap_or_else(|| {
                        "probe request timed out after 6000 ms".to_string()
                    });
                    self.mutate_synth(|s| {
                        s.outbound_ip = None;
                        s.outbound_probing = false;
                        s.outbound_probe_error = Some(reason);
                    });
                } else {
                    // Real probe; on failure the engine records the error.
                    self.engine.probe_outbound_ip(None);
                }
            }
            DemoStep::RefreshStates => {
                if !synthetic {
                    self.engine.refresh_states();
                }
            }
            DemoStep::Toast { level, text } => self.push_toast(text, level),
            DemoStep::Wait(ms) => {
                if let Some(auto) = self.automation.as_mut() {
                    auto.state = AutoState::WaitTime(Instant::now() + Duration::from_millis(ms));
                }
                return true;
            }
            DemoStep::WaitConnected(ms) => {
                if let Some(auto) = self.automation.as_mut() {
                    auto.state = AutoState::WaitCond(
                        WaitCond::Connected,
                        Instant::now() + Duration::from_millis(ms),
                    );
                }
                return true;
            }
            DemoStep::WaitRunning(ms) => {
                if let Some(auto) = self.automation.as_mut() {
                    auto.state = AutoState::WaitCond(
                        WaitCond::Running,
                        Instant::now() + Duration::from_millis(ms),
                    );
                }
                return true;
            }
            DemoStep::Frames(n) => {
                if let Some(auto) = self.automation.as_mut() {
                    auto.state = AutoState::WaitFrames(n.max(1));
                }
                return true;
            }
            DemoStep::Shot(name) => {
                let expected = self
                    .automation
                    .as_ref()
                    .map(|a| a.shots_done.load(std::sync::atomic::Ordering::SeqCst) + 1)
                    .unwrap_or(1);
                self.pending_shot = Some(name);
                if let Some(auto) = self.automation.as_mut() {
                    auto.state = AutoState::WaitShot {
                        expected,
                        deadline: Instant::now() + Duration::from_secs(10),
                    };
                }
                return true;
            }
            DemoStep::Quit => {
                if let Some(auto) = self.automation.as_mut() {
                    auto.quit_issued = true;
                    auto.index = auto.steps.len();
                }
                self.quitting = true;
                eprintln!("[demo] quit");
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return true;
            }
        }
        false
    }

    /// Interactive QA hook: watch `<capture_dir>/request`; its contents name
    /// the screenshot to take (default `capture.png`). The file is consumed.
    fn poll_capture_request(&mut self, ctx: &Context) {
        let Some(dir) = self.capture_dir.clone() else {
            return;
        };
        let req = dir.join("request");
        let Ok(raw) = std::fs::read_to_string(&req) else {
            return;
        };
        let _ = std::fs::remove_file(&req);
        let name = raw.trim();
        let raw_name = if name.is_empty() {
            "capture.png".to_string()
        } else if name.ends_with(".png") {
            name.to_string()
        } else {
            format!("{name}.png")
        };
        let safe: String = raw_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        let safe = if safe.is_empty() || safe == ".png" {
            "capture.png".to_string()
        } else {
            safe
        };
        self.pending_shot = Some(safe);
        ctx.request_repaint();
    }

    fn issue_screenshot(&mut self, ctx: &Context, name: String) {
        let (out_dir, done) = match self.automation.as_ref() {
            Some(auto) => (auto.out_dir.clone(), Some(auto.shots_done.clone())),
            None => match self.capture_dir.clone() {
                Some(dir) => (dir, None),
                None => return,
            },
        };
        if let Err(e) = std::fs::create_dir_all(&out_dir) {
            eprintln!("[demo] cannot create {}: {e}", out_dir.display());
        }
        let path = out_dir.join(&name);
        let tag = if done.is_some() { "demo" } else { "capture" };
        eprintln!("[{tag}] screenshot -> {}", path.display());
        ctx.request_screenshot(move |image| {
            let size = image.resolution();
            let pixels: &[egui::Color32] = image.pixels();
            let mut rgba = Vec::with_capacity(size[0] * size[1] * 4);
            for p in pixels {
                rgba.extend_from_slice(&p.to_array());
            }
            match image::save_buffer(
                &path,
                &rgba,
                size[0] as u32,
                size[1] as u32,
                image::ColorType::Rgba8,
            ) {
                Ok(()) => {
                    eprintln!("[{tag}] saved {}", path.display());
                    if let Some(done) = &done {
                        done.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                Err(e) => eprintln!("[{tag}] failed to save {}: {e}", path.display()),
            }
        });
    }

    // ----------------------------------------------------------------- drawing

    fn sidebar(&mut self, ui: &mut Ui, ctx: &Context, height: f32) {
        let p = theme::palette(ctx);
        let lang = self.settings.locale;
        let width = 208.0;
        let (bar, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
        ui.painter().rect_filled(bar, 0.0, p.page);
        // Subtle right divider.
        ui.painter().rect_filled(
            Rect::from_min_max(
                egui::pos2(bar.max.x - 1.0, bar.min.y + 14.0),
                egui::pos2(bar.max.x, bar.max.y - 14.0),
            ),
            0.0,
            p.divider,
        );

        // Brand + navigation.
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(bar)
                .layout(egui::Layout::top_down(egui::Align::Min)),
            |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                if let Some(icon) = &self.icon {
                    ui.image((icon.id(), egui::vec2(26.0, 26.0)));
                }
                ui.add_space(2.0);
                ui.label(
                    RichText::new("FlClash RS")
                        .size(17.0)
                        .strong()
                        .color(p.on_surface),
                );
            });
            ui.add_space(18.0);
            for (page, zh, en) in Page::nav_items() {
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    if self.sidebar_item(ui, &p, page, width - 24.0, tr(lang, zh, en)) {
                        self.page = page;
                    }
                });
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(
                    RichText::new(tr(lang, "其它", "MORE"))
                        .size(10.0)
                        .strong()
                        .color(p.on_surface_variant.gamma_multiply(0.7)),
                );
            });
            ui.add_space(6.0);
            for (page, zh, en) in Page::footer_items() {
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    if self.sidebar_item(ui, &p, page, width - 24.0, tr(lang, zh, en)) {
                        self.page = page;
                    }
                });
            }
        },
        );

        // Status card + version pinned to the bottom.
        let snap = self.active_snapshot();
        let running = snap.engine.is_running();
        let mode = snap
            .general
            .as_ref()
            .map(|g| g.mode)
            .unwrap_or(self.settings.mode);
        let card_h = 78.0;
        let bottom_h = card_h + 36.0;
        let bottom_rect = Rect::from_min_max(
            egui::pos2(bar.min.x + 12.0, bar.max.y - bottom_h - 12.0),
            egui::pos2(bar.max.x - 12.0, bar.max.y - 12.0),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(bottom_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
            |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            ui.set_width(bottom_rect.width());
            let card_w = bottom_rect.width();
            egui::Frame::new()
                .fill(p.card)
                .corner_radius(14.0)
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(card_w - 24.0);
                    ui.horizontal(|ui| {
                        let dot_color = if running { p.success } else { p.on_surface_variant };
                        components::status_dot(ui, dot_color, 7.0);
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(if running {
                                tr(lang, "引擎运行中", "Running")
                            } else {
                                tr(lang, "引擎已停止", "Stopped")
                            })
                            .size(13.0)
                            .strong()
                            .color(p.on_surface),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(mode_label(mode, lang))
                                    .size(11.0)
                                    .color(p.primary),
                            );
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "↑ {}  ↓ {}",
                                components::format_speed(snap.traffic.up),
                                components::format_speed(snap.traffic.down)
                            ))
                            .size(11.0)
                            .color(p.on_surface_variant),
                        );
                    });
                });
            ui.add_space(9.0);
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("FlClash RS v{VERSION}"))
                        .size(10.0)
                        .color(p.on_surface_variant.gamma_multiply(0.7)),
                );
            });
        });
    }

    fn sidebar_item(&self, ui: &mut Ui, p: &theme::Palette, page: Page, w: f32, label: &str) -> bool {
        let selected = self.page == page;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 40.0), egui::Sense::click());
        let hovered = resp.hovered();
        let bg = if selected {
            p.primary_container
        } else if hovered {
            p.block
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, 12.0, bg);
        }
        let fg = if selected {
            p.on_primary_container
        } else if hovered {
            p.on_surface
        } else {
            p.on_surface_variant
        };
        let icon_color = if selected { p.primary } else { fg };
        ui.painter().text(
            egui::pos2(rect.min.x + 24.0, rect.center().y),
            egui::Align2::CENTER_CENTER,
            page.icon(),
            egui::FontId::new(18.0, egui::FontFamily::Proportional),
            icon_color,
        );
        ui.painter().text(
            egui::pos2(rect.min.x + 42.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::new(14.0, egui::FontFamily::Proportional),
            fg,
        );
        resp.clicked()
    }

    fn titlebar(&mut self, ui: &mut Ui, ctx: &Context) {
        let p = theme::palette(ctx);
        let lang = self.settings.locale;
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 44.0), egui::Sense::click_and_drag());
        if resp.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if resp.double_clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        // The page title lives in the page header (`components::page_header`);
        // the title bar itself is just a drag strip plus the window controls.

        // Window controls on the right.
        let btn_w = 40.0;
        let btn_h = 30.0;
        let cy = rect.center().y;
        let mut x1 = rect.max.x - 10.0;
        let close_rect = Rect::from_min_max(
            egui::pos2(x1 - btn_w, cy - btn_h / 2.0),
            egui::pos2(x1, cy + btn_h / 2.0),
        );
        x1 -= btn_w + 2.0;
        let max_rect = Rect::from_min_max(
            egui::pos2(x1 - btn_w, cy - btn_h / 2.0),
            egui::pos2(x1, cy + btn_h / 2.0),
        );
        x1 -= btn_w + 2.0;
        let min_rect = Rect::from_min_max(
            egui::pos2(x1 - btn_w, cy - btn_h / 2.0),
            egui::pos2(x1, cy + btn_h / 2.0),
        );

        let close = window_button(
            ui,
            close_rect,
            egui_phosphor::regular::X,
            p.on_surface_variant,
            p.error,
            p.on_error,
            tr(lang, "关闭", "Close"),
        );
        if close.clicked() {
            // Close-to-tray is handled by the close-request hook in `logic`;
            // just ask the window to close normally.
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let max_icon = if maximized {
            egui_phosphor::regular::COPY
        } else {
            egui_phosphor::regular::SQUARE
        };
        let max_btn = window_button(
            ui,
            max_rect,
            max_icon,
            p.on_surface_variant,
            p.block,
            p.on_surface,
            if maximized {
                tr(lang, "还原", "Restore")
            } else {
                tr(lang, "最大化", "Maximize")
            },
        );
        if max_btn.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        let min_btn = window_button(
            ui,
            min_rect,
            egui_phosphor::regular::MINUS,
            p.on_surface_variant,
            p.block,
            p.on_surface,
            tr(lang, "最小化", "Minimize"),
        );
        if min_btn.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    fn content(&mut self, ui: &mut Ui, _ctx: &Context) {
        let rect = ui.available_rect_before_wrap();
        let _ = ui.allocate_exact_size(egui::vec2(rect.width(), rect.height()), egui::Sense::hover());
        // Padded content area per CONTRACTS §5.2: 24 left/right/top, 20 bottom.
        let padded = Rect::from_min_max(
            egui::pos2(rect.min.x + 24.0, rect.min.y + 22.0),
            egui::pos2(rect.max.x - 24.0, rect.max.y - 18.0),
        );
        let mut actions = std::mem::take(&mut self.actions);
        let mut page_state = std::mem::take(&mut self.page_state);
        let page = self.page;
        let lang = self.settings.locale;
        let dark = self.dark;
        let now_ms = self.now_ms;
        let snapshot = Arc::new(self.active_snapshot());
        let helper = self.helper.clone();
        let helper_busy = self.helper_busy;
        let paths = &self.paths;
        let store = &self.store;
        let engine = &self.engine;
        let theme = &self.theme;
        let profiles = &self.profiles;
        let settings = &mut self.settings;
        ui.scope_builder(egui::UiBuilder::new().max_rect(padded), |ui| {
            ui.set_clip_rect(rect);
            let mut cx = PageCtx {
                paths,
                store,
                engine,
                snapshot: snapshot.clone(),
                settings,
                lang,
                dark,
                theme,
                profiles,
                helper,
                helper_busy,
                actions: &mut actions,
                now_ms,
            };
            match page {
                Page::Dashboard => {
                    pages::dashboard::ui(ui, &mut cx, &mut page_state.dashboard)
                }
                Page::Proxies => pages::proxies::ui(ui, &mut cx, &mut page_state.proxies),
                Page::Profiles => pages::profiles::ui(ui, &mut cx, &mut page_state.profiles),
                Page::Requests => pages::requests::ui(ui, &mut cx, &mut page_state.requests),
                Page::Logs => pages::logs::ui(ui, &mut cx, &mut page_state.logs),
                Page::Settings => pages::settings::ui(ui, &mut cx, &mut page_state.settings),
                Page::About => pages::about::ui(ui, &mut cx, &mut page_state.about),
            }
        });
        self.actions = actions;
        self.page_state = page_state;
    }
}

fn mode_label(mode: CoreMode, lang: Lang) -> &'static str {
    match mode {
        CoreMode::Rule => tr(lang, "规则模式", "Rule mode"),
        CoreMode::Global => tr(lang, "全局模式", "Global mode"),
        CoreMode::Direct => tr(lang, "直连模式", "Direct mode"),
    }
}

fn window_button(
    ui: &mut Ui,
    rect: Rect,
    icon: &str,
    fg: Color32,
    hover_bg: Color32,
    hover_fg: Color32,
    tooltip: &str,
) -> egui::Response {
    let resp = ui.interact(rect, egui::Id::unique(("winbtn", icon)), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 8.0, hover_bg);
    }
    let color = if resp.hovered() { hover_fg } else { fg };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        icon,
        egui::FontId::new(15.0, egui::FontFamily::Proportional),
        color,
    );
    resp.on_hover_text(tooltip)
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.frame_time = ctx.input(|i| i.time);
        self.now_ms = now_millis();

        // Close request: hide to tray when configured, otherwise let eframe close.
        // Native Wayland cannot hide a window, so minimize there instead (the
        // close button still makes the window go away; restore from the taskbar).
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && !self.quitting {
            let can_hide = self.settings.minimize_on_exit
                && self.tray.is_some()
                && self.automation.is_none();
            match close_action(can_hide, self.wayland) {
                CloseAction::Hide => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    self.hidden = true;
                    eprintln!("[flclash-rs] minimized to tray");
                }
                CloseAction::Minimize => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    self.hidden = true;
                    eprintln!(
                        "[flclash-rs] minimized to tray (native Wayland: window minimized, restore from the taskbar)"
                    );
                }
                CloseAction::Quit => {
                    self.quitting = true;
                }
            }
        }

        self.sync_theme(ctx);
        self.drain_events(ctx);
        self.poll_signals(ctx);
        self.sync_live_state(ctx);
        self.first_tick(ctx);
        self.sync_helper_transition(ctx);
        self.sync_autostart();
        self.tick_auto_update(ctx);
        self.poll_capture_request(ctx);

        // Automation (scripted demo / screenshot tour) is driven from `logic`
        // so waits and timeouts keep advancing even when eframe only runs
        // logic passes (e.g. an occluded or locked desktop). Request a paint
        // whenever automation is active so `ui` still runs and screenshots can
        // be taken while the window is hidden.
        if self.automation.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            self.tick_automation(ctx);
        }

        // Keep the loop alive even when hidden so tray / signals are serviced.
        let interval = if self.hidden { 100 } else { 120 };
        ctx.request_repaint_after(Duration::from_millis(interval));
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frame += 1;
        self.now_ms = now_millis();
        if self.frame_time == 0.0 {
            self.frame_time = ctx.input(|i| i.time);
        }

        let p = theme::palette(&ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.page))
            .show(ui, |ui| {
                let full = ui.available_size();
                ui.horizontal(|ui| {
                    self.sidebar(ui, &ctx, full.y);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                        self.titlebar(ui, &ctx);
                        self.content(ui, &ctx);
                    });
                });
            });

        self.handle_actions(&ctx);
        components::toast_stack(&ctx, &mut self.toasts);

        // Screenshot requests are issued after painting so the callback captures
        // the next rendered frame.
        if let Some(name) = self.pending_shot.take() {
            self.issue_screenshot(&ctx, name);
        }

        ctx.request_repaint_after(Duration::from_millis(120));
    }

    fn on_exit(&mut self) {
        if self.proxy_applied {
            let _ = system_proxy::disable(&self.paths);
            self.proxy_applied = false;
        }
        self.tray = None;
        self.engine.shutdown();
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let [r, g, b, _] = self.theme.palette.page.to_normalized_gamma_f32();
        [r, g, b, 1.0]
    }
}

fn build_automation(options: &AppOptions) -> Option<Automation> {
    if let Some(demo_path) = options.demo.as_ref() {
        match demo::load_script(demo_path) {
            Some(steps) => {
                let out = options
                    .screenshot_dir
                    .clone()
                    .unwrap_or_else(|| demo::demo_out_dir(demo_path, None));
                return Some(Automation::new(steps, out));
            }
            None => {
                eprintln!("[demo] no usable script at {}", demo_path.display());
            }
        }
    }
    if let Some(shot_dir) = options.screenshot_dir.as_ref() {
        return Some(Automation::new(
            demo::parse_script(demo::BUILTIN_TOUR),
            shot_dir.clone(),
        ));
    }
    None
}

/// Build the window icon (1024×1024 PNG) for `ViewportBuilder::with_icon`.
pub fn window_icon(paths: &Paths) -> Option<Arc<egui::IconData>> {
    let path = paths.icon_png()?;
    let img = image::open(&path).ok()?.to_rgba8();
    let (width, height) = (img.width(), img.height());
    Some(Arc::new(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    }))
}

fn load_icon_texture(ctx: &Context, paths: &Paths) -> Option<egui::TextureHandle> {
    let path = paths.icon_png()?;
    let img = image::open(&path).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    Some(ctx.load_texture("flclash-icon", color, egui::TextureOptions::LINEAR))
}

/// How long an in-flight switch to helper-managed startup waits for the new
/// core to show up as helper-managed before another attempt is allowed.
const HELPER_SWITCH_TIMEOUT: Duration = Duration::from_secs(20);

/// Action decided by [`helper_switch_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelperSwitch {
    None,
    /// Restart the running direct core so it is spawned through the helper.
    ToHelper,
}

/// Whether the currently running core should be restarted through the helper.
///
/// Level triggered: a usable helper plus a running engine whose core was not
/// started through the helper always asks for the switch. That makes the
/// outcome independent of event ordering — the helper becoming usable before,
/// during or after the engine reaches `Running` all converge to the same
/// helper-managed core (whereas a one-shot edge could be consumed while the
/// engine was still applying a profile and never fire again).
fn helper_switch_action(
    helper_usable: bool,
    engine_running: bool,
    core_via_helper: bool,
) -> HelperSwitch {
    if helper_usable && engine_running && !core_via_helper {
        HelperSwitch::ToHelper
    } else {
        HelperSwitch::None
    }
}

/// What a titlebar/window close request should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseAction {
    /// Hide the window and keep running in the tray (X11, macOS, Windows).
    Hide,
    /// Native Wayland cannot hide a window; minimize it instead so the close
    /// button still makes it go away (restore from the taskbar).
    Minimize,
    /// Quit the application (minimize-on-exit disabled or no tray available).
    Quit,
}

/// Decide how a close request is handled. `can_hide` mirrors the
/// minimize-on-exit setting combined with tray availability; `native_wayland`
/// is true when winit runs on its Wayland backend.
pub fn close_action(can_hide: bool, native_wayland: bool) -> CloseAction {
    if !can_hide {
        CloseAction::Quit
    } else if native_wayland {
        CloseAction::Minimize
    } else {
        CloseAction::Hide
    }
}

/// True when the process is running on winit's native Wayland backend.
///
/// `main` removes `WAYLAND_DISPLAY`/`WAYLAND_SOCKET` whenever it selects
/// X11/XWayland (the default whenever `DISPLAY` is available), so their
/// presence here means the native Wayland backend is in use.
pub fn native_wayland_backend() -> bool {
    wayland_env(
        std::env::var_os("WAYLAND_DISPLAY").is_some(),
        std::env::var_os("WAYLAND_SOCKET").is_some(),
    )
}

fn wayland_env(wayland_display: bool, wayland_socket: bool) -> bool {
    wayland_display || wayland_socket
}

/// What the first tick should do when the app was asked to start minimized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupVisibility {
    /// No tray is available: show the window instead of staying hidden.
    Show,
    /// Hide the window to the tray (X11/XWayland can unmap it).
    Hide,
    /// Native Wayland cannot hide a window; minimize it instead.
    Minimize,
}

/// Decide the visibility of a "started minimized" window.
///
/// eframe always maps the root window after the first painted frame (to avoid
/// a white flash), which overrides `ViewportBuilder::with_visible(false)`;
/// this tells `first_tick` how to put it away again.
pub fn startup_visibility(tray_present: bool, native_wayland: bool) -> StartupVisibility {
    if !tray_present {
        StartupVisibility::Show
    } else if native_wayland {
        StartupVisibility::Minimize
    } else {
        StartupVisibility::Hide
    }
}

/// Profile that "connect" should apply: the selected one when it still exists,
/// otherwise the first stored profile. `None` only when no profiles exist at
/// all — connecting must never start a profile-less core.
fn resolve_start_profile(current: Option<i64>, profiles: &[Profile]) -> Option<i64> {
    current
        .filter(|id| profiles.iter().any(|p| p.id == *id))
        .or_else(|| profiles.first().map(|p| p.id))
}

#[cfg(test)]
mod helper_transition_tests {
    use super::{HelperSwitch, helper_switch_action};

    #[test]
    fn usable_helper_switches_a_running_direct_core() {
        assert_eq!(
            helper_switch_action(true, true, false),
            HelperSwitch::ToHelper
        );
    }

    #[test]
    fn switch_is_skipped_for_unusable_helpers_stopped_engines_and_helper_cores() {
        assert_eq!(helper_switch_action(false, true, false), HelperSwitch::None);
        assert_eq!(helper_switch_action(true, false, false), HelperSwitch::None);
        assert_eq!(helper_switch_action(true, true, true), HelperSwitch::None);
        assert_eq!(helper_switch_action(false, true, true), HelperSwitch::None);
        assert_eq!(helper_switch_action(false, false, false), HelperSwitch::None);
    }

    #[test]
    fn switch_survives_helper_becoming_usable_before_the_engine_runs() {
        // Install finished while the engine was still applying: nothing to
        // restart yet, and the helper readiness must not be "used up".
        assert_eq!(helper_switch_action(true, false, false), HelperSwitch::None);
        // The engine reaches Running with a direct core later: switch now.
        assert_eq!(
            helper_switch_action(true, true, false),
            HelperSwitch::ToHelper
        );
        // Once the replacement core is helper-managed the state is settled.
        assert_eq!(helper_switch_action(true, true, true), HelperSwitch::None);
    }

    #[test]
    fn switch_is_never_asked_for_a_helper_managed_core() {
        // A helper-managed core stays as-is whether the helper is usable or
        // its status momentarily reads as not running; the engine's exit
        // monitor handles a dead core, and a reconnect consults the helper
        // status afresh in `core_process::spawn`.
        assert_eq!(helper_switch_action(true, true, true), HelperSwitch::None);
        assert_eq!(helper_switch_action(false, true, true), HelperSwitch::None);
    }
}

#[cfg(test)]
mod close_action_tests {
    use super::{CloseAction, StartupVisibility, close_action, startup_visibility, wayland_env};

    #[test]
    fn close_hides_to_tray_on_x11_when_minimize_on_exit_is_enabled() {
        assert_eq!(close_action(true, false), CloseAction::Hide);
    }

    #[test]
    fn close_minimizes_on_native_wayland_instead_of_hiding() {
        assert_eq!(close_action(true, true), CloseAction::Minimize);
    }

    #[test]
    fn close_quits_when_hiding_is_not_possible_or_disabled() {
        assert_eq!(close_action(false, false), CloseAction::Quit);
        assert_eq!(close_action(false, true), CloseAction::Quit);
    }

    #[test]
    fn wayland_backend_is_detected_from_either_wayland_variable() {
        assert!(wayland_env(true, false));
        assert!(wayland_env(false, true));
        assert!(wayland_env(true, true));
        assert!(!wayland_env(false, false));
    }

    #[test]
    fn started_minimized_hides_on_x11_minimizes_on_wayland_and_shows_without_tray() {
        assert_eq!(startup_visibility(true, false), StartupVisibility::Hide);
        assert_eq!(startup_visibility(true, true), StartupVisibility::Minimize);
        assert_eq!(startup_visibility(false, false), StartupVisibility::Show);
        assert_eq!(startup_visibility(false, true), StartupVisibility::Show);
    }
}

#[cfg(test)]
mod start_profile_tests {
    use super::{Profile, resolve_start_profile};

    fn profile(id: i64) -> Profile {
        let mut p = Profile::new_url("p", "https://example.com/sub.yaml");
        p.id = id;
        p
    }

    #[test]
    fn selected_profile_wins_when_it_still_exists() {
        assert_eq!(
            resolve_start_profile(Some(2), &[profile(1), profile(2)]),
            Some(2)
        );
    }

    #[test]
    fn falls_back_to_the_first_profile_when_selection_is_missing_or_stale() {
        assert_eq!(
            resolve_start_profile(None, &[profile(7), profile(8)]),
            Some(7)
        );
        assert_eq!(
            resolve_start_profile(Some(99), &[profile(7), profile(8)]),
            Some(7)
        );
    }

    #[test]
    fn no_profiles_means_nothing_to_start() {
        assert_eq!(resolve_start_profile(Some(1), &[]), None);
        assert_eq!(resolve_start_profile(None, &[]), None);
    }
}
