//! StatusNotifier / AppIndicator tray icon, implemented with `ksni` 0.3.
//!
//! Owner: core-system (C).
//!
//! The tray lives on its own thread with a small current-thread Tokio runtime,
//! so the GUI never has to be `Send`/async-aware. [`spawn_tray`] waits (for a
//! bounded time) for the D-Bus registration result and returns `None` — after
//! logging why — when no StatusNotifierWatcher/host is available; it never
//! panics and never blocks for longer than [`STARTUP_TIMEOUT`]. State updates
//! travel over an unbounded channel and are applied in place through
//! `Handle::update`, updating tooltip, icon and menu without a restart.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{Icon, MenuItem, ToolTip, Tray, TrayMethods};
use tokio::sync::mpsc as tokio_mpsc;

use crate::model::CoreMode;
use crate::paths;

/// Events emitted by user interaction with the tray icon.
#[derive(Debug, Clone)]
pub enum TrayEvent {
    /// Left click / "Show": bring the main window to the front.
    Show,
    /// Toggle the core engine (start if stopped, stop if running).
    ToggleEngine,
    /// Switch the proxy mode.
    SetMode(CoreMode),
    /// Quit the application.
    Quit,
}

/// State pushed into the tray by the application.
#[derive(Debug, Clone)]
pub struct TrayState {
    pub running: bool,
    pub mode: CoreMode,
    pub tooltip: String,
    pub icon_png: Option<Vec<u8>>,
}

impl Default for TrayState {
    fn default() -> Self {
        TrayState {
            running: false,
            mode: CoreMode::Rule,
            tooltip: "FlClash RS".to_string(),
            icon_png: None,
        }
    }
}

const TRAY_THREAD_NAME: &str = "flclash-tray";
/// Pixmap sizes offered to the StatusNotifier host (largest first).
const ICON_SIZES: [u32; 2] = [64, 32];
/// Maximum time `spawn_tray` waits for the D-Bus registration result.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum time [`TrayHandle`]'s `Drop` waits for the tray thread to finish.
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(800);
/// Maximum time the tray thread gives ksni's graceful shutdown before exiting.
const INNER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);
/// Icon theme name used when no pixmap is available.
const TRAY_ICON_NAME: &str = "flclash-rs";
/// Tooltip title shown by the host.
const TRAY_TITLE: &str = "FlClash RS";

// ---------------------------------------------------------------------------
// Localised menu labels
// ---------------------------------------------------------------------------

/// Menu labels. Chinese when the process locale is Chinese, English otherwise.
/// The GUI is bilingual (zh/en) and the tray has no access to settings, so it
/// follows the locale environment.
#[derive(Debug, Clone, Copy)]
struct Labels {
    show: &'static str,
    toggle_start: &'static str,
    toggle_stop: &'static str,
    mode: &'static str,
    rule: &'static str,
    global: &'static str,
    direct: &'static str,
    quit: &'static str,
}

impl Labels {
    fn detect() -> Self {
        if detect_zh_locale() {
            Labels {
                show: "显示主窗口",
                toggle_start: "启动内核",
                toggle_stop: "停止内核",
                mode: "代理模式",
                rule: "规则模式",
                global: "全局模式",
                direct: "直连模式",
                quit: "退出",
            }
        } else {
            Labels {
                show: "Show",
                toggle_start: "Start Engine",
                toggle_stop: "Stop Engine",
                mode: "Proxy Mode",
                rule: "Rule",
                global: "Global",
                direct: "Direct",
                quit: "Quit",
            }
        }
    }
}

/// Whether the locale environment selects Chinese (`LC_ALL` > `LC_MESSAGES` >
/// `LANG`, first non-empty wins).
fn detect_zh_locale() -> bool {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        match std::env::var(key) {
            Ok(value) => {
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                return value.to_ascii_lowercase().starts_with("zh");
            }
            Err(_) => continue,
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Icon handling
// ---------------------------------------------------------------------------

/// Decode a PNG and render ARGB32 network-byte-order pixmaps for the tray.
/// Returns `None` when the data is not a decodable image.
fn decode_icon(png: &[u8]) -> Option<Vec<Icon>> {
    let image = image::load_from_memory(png).ok()?;
    let mut icons = Vec::with_capacity(ICON_SIZES.len());
    for size in ICON_SIZES {
        let resized = image.resize_exact(size, size, image::imageops::FilterType::Lanczos3);
        let mut data = resized.into_rgba8().into_vec();
        if data.len() % 4 != 0 {
            continue;
        }
        // ksni expects ARGB32 in network byte order; the image is RGBA.
        for pixel in data.chunks_exact_mut(4) {
            pixel.rotate_right(1);
        }
        icons.push(Icon {
            width: size as i32,
            height: size as i32,
            data,
        });
    }
    if icons.is_empty() {
        None
    } else {
        Some(icons)
    }
}

/// Read the bundled application icon as a fallback when the caller's
/// `TrayState` carries no PNG (e.g. before settings/assets are loaded).
fn fallback_icon_png() -> Option<Vec<u8>> {
    let path: PathBuf = paths::discover_assets()?.join("images").join("icon.png");
    std::fs::read(path).ok()
}

fn with_fallback_icon(mut state: TrayState, fallback: Option<&[u8]>) -> TrayState {
    if state.icon_png.is_none() {
        if let Some(png) = fallback {
            state.icon_png = Some(png.to_vec());
        }
    }
    state
}

// ---------------------------------------------------------------------------
// ksni Tray implementation
// ---------------------------------------------------------------------------

struct FlClashTray {
    state: TrayState,
    icons: Vec<Icon>,
    labels: Labels,
    events: Sender<TrayEvent>,
}

impl FlClashTray {
    fn new(state: TrayState, labels: Labels, events: Sender<TrayEvent>) -> Self {
        let icons = state
            .icon_png
            .as_deref()
            .and_then(decode_icon)
            .unwrap_or_default();
        FlClashTray {
            state,
            icons,
            labels,
            events,
        }
    }
}

impl Tray for FlClashTray {
    fn id(&self) -> String {
        "flclash-rs".to_string()
    }

    fn title(&self) -> String {
        TRAY_TITLE.to_string()
    }

    fn icon_name(&self) -> String {
        if self.icons.is_empty() {
            TRAY_ICON_NAME.to_string()
        } else {
            String::new()
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icons.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: TRAY_TITLE.to_string(),
            description: self.state.tooltip.clone(),
            ..Default::default()
        }
    }

    /// Left click on the icon brings the main window to the front.
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.events.send(TrayEvent::Show);
    }

    /// Keep the service alive when the StatusNotifierWatcher goes away: GNOME
    /// Shell restarts its watcher on Xorg and ksni re-registers automatically
    /// when it comes back. Returning `true` keeps the connection open.
    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        eprintln!("[flclash] tray: StatusNotifierWatcher went offline ({reason:?}); waiting for it to return");
        true
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let show_events = self.events.clone();
        let toggle_events = self.events.clone();
        let mode_events = self.events.clone();
        let quit_events = self.events.clone();

        let show = StandardItem {
            label: self.labels.show.to_string(),
            activate: Box::new(move |_tray: &mut Self| {
                let _ = show_events.send(TrayEvent::Show);
            }),
            ..Default::default()
        };
        let toggle = StandardItem {
            label: if self.state.running {
                self.labels.toggle_stop.to_string()
            } else {
                self.labels.toggle_start.to_string()
            },
            activate: Box::new(move |_tray: &mut Self| {
                let _ = toggle_events.send(TrayEvent::ToggleEngine);
            }),
            ..Default::default()
        };

        let mode = self.state.mode;
        let mode_entry = |label: &'static str, target: CoreMode| -> MenuItem<Self> {
            let events = mode_events.clone();
            CheckmarkItem {
                label: label.to_string(),
                checked: mode == target,
                activate: Box::new(move |_tray: &mut Self| {
                    let _ = events.send(TrayEvent::SetMode(target));
                }),
                ..Default::default()
            }
            .into()
        };
        let mode_submenu = SubMenu {
            label: self.labels.mode.to_string(),
            submenu: vec![
                mode_entry(self.labels.rule, CoreMode::Rule),
                mode_entry(self.labels.global, CoreMode::Global),
                mode_entry(self.labels.direct, CoreMode::Direct),
            ],
            ..Default::default()
        };

        let quit = StandardItem {
            label: self.labels.quit.to_string(),
            activate: Box::new(move |_tray: &mut Self| {
                let _ = quit_events.send(TrayEvent::Quit);
            }),
            ..Default::default()
        };

        vec![
            show.into(),
            toggle.into(),
            MenuItem::Separator,
            mode_submenu.into(),
            MenuItem::Separator,
            quit.into(),
        ]
    }
}

// ---------------------------------------------------------------------------
// Tray thread and handle
// ---------------------------------------------------------------------------

enum TrayCommand {
    Update(Box<TrayState>),
    Shutdown,
}

/// Handle to the running tray thread. `Send + Sync`; dropping it shuts the
/// tray down (bounded wait, never blocks for long).
pub struct TrayHandle {
    commands: tokio_mpsc::UnboundedSender<TrayCommand>,
    thread: Mutex<Option<JoinHandle<()>>>,
    done: Mutex<Option<Receiver<()>>>,
}

impl TrayHandle {
    /// Push a new state to the tray thread. Tooltip, icon and menu items are
    /// updated in place; identical states are ignored.
    pub fn update(&self, state: TrayState) {
        let _ = self.commands.send(TrayCommand::Update(Box::new(state)));
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        // Ask the tray thread to shut down and give it a bounded moment to
        // leave the D-Bus bus before returning.
        let _ = self.commands.send(TrayCommand::Shutdown);
        let finished = match self.done.lock() {
            Ok(mut guard) => match guard.take() {
                Some(rx) => matches!(rx.recv_timeout(SHUTDOWN_JOIN_TIMEOUT), Ok(())),
                None => true,
            },
            Err(_) => false,
        };
        if let Ok(mut guard) = self.thread.lock() {
            if let Some(handle) = guard.take() {
                if finished {
                    let _ = handle.join();
                }
                // Otherwise detach: the thread only owns its D-Bus connection
                // and runtime, and exits as soon as ksni's shutdown completes.
            }
        }
    }
}

/// Spawn the tray thread and register the StatusNotifierItem on the session
/// bus. Returns `None` (after logging the reason) when the tray cannot be
/// shown, e.g. when no StatusNotifierWatcher/host is available. Never panics
/// and waits at most [`STARTUP_TIMEOUT`] for the registration result.
pub fn spawn_tray(events: Sender<TrayEvent>, initial: TrayState) -> Option<TrayHandle> {
    let (command_tx, command_rx) = tokio_mpsc::unbounded_channel::<TrayCommand>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let fallback_icon = fallback_icon_png();
    let labels = Labels::detect();

    let thread = thread::Builder::new()
        .name(TRAY_THREAD_NAME.to_string())
        .spawn(move || {
            tray_thread_main(
                command_rx,
                events,
                initial,
                labels,
                fallback_icon,
                ready_tx,
                done_tx,
            );
        });
    let thread = match thread {
        Ok(thread) => thread,
        Err(err) => {
            eprintln!("[flclash] tray icon unavailable: could not spawn tray thread: {err}");
            return None;
        }
    };

    let ready = match ready_rx.recv_timeout(STARTUP_TIMEOUT) {
        Ok(ready) => ready,
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "tray did not finish starting within {}s",
            STARTUP_TIMEOUT.as_secs()
        )),
        Err(RecvTimeoutError::Disconnected) => Err("tray thread exited during startup".to_string()),
    };
    match ready {
        Ok(()) => Some(TrayHandle {
            commands: command_tx,
            thread: Mutex::new(Some(thread)),
            done: Mutex::new(Some(done_rx)),
        }),
        Err(err) => {
            eprintln!("[flclash] tray icon unavailable: {err}");
            // The thread is about to exit (or is stuck in D-Bus); detach
            // instead of blocking the caller.
            drop(thread);
            None
        }
    }
}

fn tray_thread_main(
    command_rx: tokio_mpsc::UnboundedReceiver<TrayCommand>,
    events: Sender<TrayEvent>,
    initial: TrayState,
    labels: Labels,
    fallback_icon: Option<Vec<u8>>,
    ready: Sender<Result<(), String>>,
    done: Sender<()>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            let _ = ready.send(Err(format!("could not start tray runtime: {err}")));
            let _ = done.send(());
            return;
        }
    };
    runtime.block_on(tray_async_main(
        command_rx,
        events,
        initial,
        labels,
        fallback_icon,
        ready,
    ));
    // Tell `TrayHandle::drop` that the thread is done with the bus.
    let _ = done.send(());
}

fn describe_spawn_error(err: &ksni::Error) -> String {
    match err {
        ksni::Error::Watcher(watcher) => format!(
            "no StatusNotifierWatcher available ({watcher}); this desktop may not provide a system tray"
        ),
        ksni::Error::Dbus(dbus) => format!("D-Bus session bus unavailable ({dbus})"),
        ksni::Error::WontShow => {
            "no StatusNotifier host is registered; the tray icon cannot be shown".to_string()
        }
        other => format!("tray registration failed: {other}"),
    }
}

async fn tray_async_main(
    mut command_rx: tokio_mpsc::UnboundedReceiver<TrayCommand>,
    events: Sender<TrayEvent>,
    initial: TrayState,
    labels: Labels,
    fallback_icon: Option<Vec<u8>>,
    ready: Sender<Result<(), String>>,
) {
    let initial = with_fallback_icon(initial, fallback_icon.as_deref());
    let tray = FlClashTray::new(initial, labels, events);
    let mut current = tray.state.clone();

    let handle = match tray.spawn().await {
        Ok(handle) => handle,
        Err(err) => {
            let _ = ready.send(Err(describe_spawn_error(&err)));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        // The caller gave up waiting; shut down immediately.
        let _ = tokio::time::timeout(INNER_SHUTDOWN_TIMEOUT, handle.shutdown()).await;
        return;
    }

    while let Some(command) = command_rx.recv().await {
        match command {
            TrayCommand::Update(state) => {
                let state = with_fallback_icon(*state, fallback_icon.as_deref());
                if state.running == current.running
                    && state.mode == current.mode
                    && state.tooltip == current.tooltip
                    && state.icon_png == current.icon_png
                {
                    continue;
                }
                let icons = state
                    .icon_png
                    .as_deref()
                    .and_then(decode_icon)
                    .unwrap_or_default();
                let updated = handle
                    .update(|tray: &mut FlClashTray| {
                        tray.state = state.clone();
                        tray.icons = icons;
                    })
                    .await;
                if updated.is_none() {
                    // The D-Bus side is gone; nothing left to update.
                    break;
                }
                current = state;
            }
            TrayCommand::Shutdown => break,
        }
    }
    let _ = tokio::time::timeout(INNER_SHUTDOWN_TIMEOUT, handle.shutdown()).await;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Instant;

    // --- helpers ----------------------------------------------------------

    fn sample_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba(rgba));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    }

    fn tray_with(state: TrayState) -> (FlClashTray, Receiver<TrayEvent>) {
        let (tx, rx) = mpsc::channel();
        let tray = FlClashTray::new(state, Labels::detect(), tx);
        (tray, rx)
    }

    // --- icon decoding ----------------------------------------------------

    #[test]
    fn decode_icon_resizes_and_packs_argb_pixmaps() {
        // Uniform colour so the resized pixels are exactly predictable.
        let png = sample_png(16, 8, [10, 20, 30, 200]);
        let icons = decode_icon(&png).expect("valid png should decode");
        assert_eq!(icons.len(), ICON_SIZES.len());
        for (icon, size) in icons.iter().zip(ICON_SIZES) {
            assert_eq!(icon.width, size as i32);
            assert_eq!(icon.height, size as i32);
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
            // RGBA [10, 20, 30, 200] rotated right by one byte -> ARGB.
            assert_eq!(
                &icon.data[0..4],
                &[200, 10, 20, 30],
                "argb packing for {size}px"
            );
        }
    }

    #[test]
    fn decode_icon_rejects_invalid_data() {
        assert!(decode_icon(b"").is_none());
        assert!(decode_icon(b"not a png").is_none());
        // A truncated PNG header is not decodable.
        let png = sample_png(4, 4, [1, 2, 3, 4]);
        assert!(decode_icon(&png[..png.len() / 2]).is_none());
    }

    #[test]
    fn fallback_icon_fills_only_a_missing_png() {
        let fallback = vec![1u8, 2, 3];
        let state = with_fallback_icon(TrayState::default(), Some(&fallback));
        assert_eq!(state.icon_png.as_deref(), Some(fallback.as_slice()));

        let own = vec![9u8, 9];
        let state = TrayState {
            icon_png: Some(own.clone()),
            ..TrayState::default()
        };
        let state = with_fallback_icon(state, Some(&fallback));
        assert_eq!(state.icon_png, Some(own), "caller-provided icon wins");

        let state = with_fallback_icon(TrayState::default(), None);
        assert_eq!(state.icon_png, None);
    }

    // --- labels -----------------------------------------------------------

    #[test]
    fn labels_follow_the_locale_environment() {
        let _lock = crate::system::test_support::env_lock();
        let keys = ["LC_ALL", "LC_MESSAGES", "LANG"];
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = keys
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect();
        let restore = || {
            for (key, value) in &saved {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        };

        std::env::remove_var("LC_ALL");
        std::env::remove_var("LC_MESSAGES");
        std::env::set_var("LANG", "zh_CN.UTF-8");
        assert!(detect_zh_locale(), "LANG=zh_CN should select Chinese");
        assert_eq!(Labels::detect().show, "显示主窗口");

        std::env::set_var("LANG", "en_US.UTF-8");
        assert!(!detect_zh_locale(), "LANG=en_US should select English");
        assert_eq!(Labels::detect().show, "Show");

        // LC_ALL wins over LANG.
        std::env::set_var("LC_ALL", "zh_TW.UTF-8");
        std::env::set_var("LANG", "en_US.UTF-8");
        assert!(detect_zh_locale(), "non-empty LC_ALL must take precedence");
        assert_eq!(Labels::detect().quit, "退出");

        // An empty LC_ALL falls through to the next variable.
        std::env::set_var("LC_ALL", "");
        std::env::set_var("LC_MESSAGES", "en_GB.UTF-8");
        assert!(
            !detect_zh_locale(),
            "empty LC_ALL falls through to LC_MESSAGES"
        );
        assert_eq!(Labels::detect().quit, "Quit");

        // No relevant variable at all -> English.
        for key in keys {
            std::env::remove_var(key);
        }
        assert!(!detect_zh_locale());
        assert_eq!(Labels::detect().mode, "Proxy Mode");

        restore();
    }

    // --- trait accessors --------------------------------------------------

    #[test]
    fn tray_accessors_reflect_state() {
        let state = TrayState {
            running: true,
            mode: CoreMode::Global,
            tooltip: "FlClash RS · running".to_string(),
            icon_png: Some(sample_png(8, 8, [1, 2, 3, 255])),
        };
        let (tray, _rx) = tray_with(state);
        assert_eq!(tray.id(), "flclash-rs");
        assert_eq!(tray.title(), "FlClash RS");
        assert_eq!(tray.icon_name(), "", "pixmaps present: no theme icon name");
        let pixmaps = tray.icon_pixmap();
        assert_eq!(pixmaps.len(), 2);
        let tip = tray.tool_tip();
        assert_eq!(tip.title, "FlClash RS");
        assert_eq!(tip.description, "FlClash RS · running");

        // Without a decodable icon, fall back to a theme icon name.
        let (tray, _rx) = tray_with(TrayState {
            icon_png: None,
            ..TrayState::default()
        });
        assert_eq!(tray.icon_name(), "flclash-rs");
        assert!(tray.icon_pixmap().is_empty());
        let (tray, _rx) = tray_with(TrayState {
            icon_png: Some(b"not a png".to_vec()),
            ..TrayState::default()
        });
        assert_eq!(
            tray.icon_name(),
            "flclash-rs",
            "undecodable icon falls back to the theme name"
        );
        assert!(tray.icon_pixmap().is_empty());
    }

    // --- menu structure and callbacks ------------------------------------

    #[test]
    fn menu_lists_show_toggle_mode_and_quit_for_a_stopped_engine() {
        let (mut tray, rx) = tray_with(TrayState {
            running: false,
            mode: CoreMode::Rule,
            tooltip: "FlClash RS".to_string(),
            icon_png: None,
        });
        let labels = tray.labels;
        let menu = tray.menu();
        assert_eq!(menu.len(), 6, "show, toggle, sep, mode, sep, quit");
        assert!(matches!(&menu[2], MenuItem::Separator));
        assert!(matches!(&menu[4], MenuItem::Separator));

        // 1. Show
        let MenuItem::Standard(show) = &menu[0] else {
            panic!("menu[0] should be a standard item");
        };
        assert_eq!(show.label, labels.show);
        (show.activate)(&mut tray);
        assert!(matches!(rx.try_recv(), Ok(TrayEvent::Show)));

        // 2. Toggle engine (start, because stopped)
        let MenuItem::Standard(toggle) = &menu[1] else {
            panic!("menu[1] should be a standard item");
        };
        assert_eq!(toggle.label, labels.toggle_start);
        (toggle.activate)(&mut tray);
        assert!(matches!(rx.try_recv(), Ok(TrayEvent::ToggleEngine)));

        // 4. Mode submenu with Rule checked and three radio-style options.
        let MenuItem::SubMenu(submenu) = &menu[3] else {
            panic!("menu[3] should be a submenu");
        };
        assert_eq!(submenu.label, labels.mode);
        assert_eq!(submenu.submenu.len(), 3);
        let expected = [
            (labels.rule, CoreMode::Rule, true),
            (labels.global, CoreMode::Global, false),
            (labels.direct, CoreMode::Direct, false),
        ];
        for (entry, (label, mode, checked)) in submenu.submenu.iter().zip(expected) {
            let MenuItem::Checkmark(item) = entry else {
                panic!("mode entries should be checkmarks");
            };
            assert_eq!(item.label, label);
            assert_eq!(item.checked, checked, "checked state for {label}");
            (item.activate)(&mut tray);
            match rx.try_recv() {
                Ok(TrayEvent::SetMode(got)) => assert_eq!(got, mode),
                other => panic!("expected SetMode({mode:?}), got {other:?}"),
            }
        }

        // 6. Quit
        let MenuItem::Standard(quit) = &menu[5] else {
            panic!("menu[5] should be a standard item");
        };
        assert_eq!(quit.label, labels.quit);
        (quit.activate)(&mut tray);
        assert!(matches!(rx.try_recv(), Ok(TrayEvent::Quit)));
    }

    #[test]
    fn menu_reflects_a_running_engine_and_selected_mode() {
        let (tray, _rx) = tray_with(TrayState {
            running: true,
            mode: CoreMode::Direct,
            tooltip: "FlClash RS".to_string(),
            icon_png: None,
        });
        let labels = tray.labels;
        let menu = tray.menu();
        let MenuItem::Standard(toggle) = &menu[1] else {
            panic!("menu[1] should be a standard item");
        };
        assert_eq!(
            toggle.label, labels.toggle_stop,
            "running engine offers Stop"
        );

        let MenuItem::SubMenu(submenu) = &menu[3] else {
            panic!("menu[3] should be a submenu");
        };
        let checked: Vec<&str> = submenu
            .submenu
            .iter()
            .filter_map(|entry| match entry {
                MenuItem::Checkmark(item) if item.checked => Some(item.label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            checked,
            vec![labels.direct],
            "only Direct should be checked"
        );
    }

    #[test]
    fn activate_emits_show_and_watcher_offline_keeps_the_service() {
        let (mut tray, rx) = tray_with(TrayState::default());
        tray.activate(10, 20);
        assert!(matches!(rx.try_recv(), Ok(TrayEvent::Show)));
        assert!(
            tray.watcher_offline(ksni::OfflineReason::No),
            "GNOME Shell restarts its watcher; keep the service alive to re-register"
        );
    }

    #[test]
    fn default_state_is_a_stopped_rule_mode_tray() {
        let state = TrayState::default();
        assert!(!state.running);
        assert_eq!(state.mode, CoreMode::Rule);
        assert_eq!(state.tooltip, "FlClash RS");
        assert_eq!(state.icon_png, None);
    }

    // --- live D-Bus tests -------------------------------------------------

    const DBUS_DEST: &str = "org.freedesktop.DBus";
    const DBUS_PATH: &str = "/org/freedesktop/DBus";
    const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";

    fn gdbus(args: &[&str]) -> Option<String> {
        let output = Command::new("gdbus").args(args).output().ok()?;
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn gdbus_available() -> bool {
        // `gdbus --version` exits non-zero on the gdbus shipped with glib;
        // `--help` succeeds whenever the binary is present.
        Command::new("gdbus")
            .arg("--help")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    fn name_has_owner(dest: &str, name: &str) -> bool {
        gdbus(&[
            "call",
            "--session",
            "--dest",
            dest,
            "--object-path",
            DBUS_PATH,
            "--method",
            "org.freedesktop.DBus.NameHasOwner",
            name,
        ])
        .map(|out| out.contains("true"))
        .unwrap_or(false)
    }

    fn list_names() -> Vec<String> {
        let Some(out) = gdbus(&[
            "call",
            "--session",
            "--dest",
            DBUS_DEST,
            "--object-path",
            DBUS_PATH,
            "--method",
            "org.freedesktop.DBus.ListNames",
        ]) else {
            return Vec::new();
        };
        out.split('\'')
            .filter(|part| part.starts_with("org.") || part.starts_with(':'))
            .map(str::to_string)
            .collect()
    }

    fn sni_property(bus_name: &str, property: &str) -> Option<String> {
        gdbus(&[
            "call",
            "--session",
            "--dest",
            bus_name,
            "--object-path",
            "/StatusNotifierItem",
            "--method",
            "org.freedesktop.DBus.Properties.Get",
            "org.kde.StatusNotifierItem",
            property,
        ])
    }

    fn menu_layout(bus_name: &str) -> Option<String> {
        gdbus(&[
            "call",
            "--session",
            "--dest",
            bus_name,
            "--object-path",
            "/MenuBar",
            "--method",
            "com.canonical.dbusmenu.GetLayout",
            "--",
            "0",
            "-1",
            "[]",
        ])
    }

    fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut check: F) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if check() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Whether a menu layout entry with `label` is checked (`toggle-state` 1).
    /// The property dict order is not guaranteed, so search a small window
    /// after the label.
    fn layout_label_is_checked(layout: &str, label: &str) -> bool {
        let needle = format!("'label': <'{label}'>");
        let Some(pos) = layout.find(&needle) else {
            return false;
        };
        let window = &layout[pos + needle.len()..];
        let end = window.find("'label':").unwrap_or(window.len()).min(160);
        window[..end].contains("'toggle-state': <1>")
    }

    /// Live end-to-end test: registers a real StatusNotifierItem on the session
    /// bus, checks icon/tooltip/menu over D-Bus, triggers `Activate`, updates
    /// the state in place and verifies the bus name is released on drop.
    /// Ignored by default because it needs a live graphical session:
    ///
    /// ```text
    /// cargo test -p flclash-core --lib system::tray::tests::live_tray \
    ///     -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "needs a live D-Bus session with a StatusNotifierWatcher and gdbus"]
    fn live_tray_registers_updates_and_unregisters() {
        if !gdbus_available() {
            eprintln!("[live-test] gdbus is not installed; skipping");
            return;
        }
        if !name_has_owner(DBUS_DEST, WATCHER_NAME) {
            eprintln!("[live-test] no StatusNotifierWatcher on the session bus; skipping");
            return;
        }

        let (events_tx, events_rx) = mpsc::channel::<TrayEvent>();
        let initial = TrayState {
            running: false,
            mode: CoreMode::Rule,
            tooltip: "FlClash RS · 已停止".to_string(),
            icon_png: None,
        };
        let Some(handle) = spawn_tray(events_tx, initial) else {
            eprintln!(
                "[live-test] spawn_tray returned None although a watcher is present; cannot verify"
            );
            return;
        };

        // Find the bus name ksni acquired: org.kde.StatusNotifierItem-<pid>-<n>.
        let pid = std::process::id();
        let prefix = format!("org.kde.StatusNotifierItem-{pid}-");
        let mut bus_name: Option<String> = None;
        assert!(
            wait_until(Duration::from_secs(3), || {
                bus_name = list_names()
                    .into_iter()
                    .find(|name| name.starts_with(&prefix));
                bus_name.is_some()
            }),
            "tray should acquire a {prefix}* bus name"
        );
        let bus_name = bus_name.expect("bus name");
        eprintln!("[live-test] tray registered as {bus_name}");

        // Icon: fallback assets/images/icon.png rendered as 64px and 32px pixmaps.
        let pixmap = sni_property(&bus_name, "IconPixmap").expect("read IconPixmap");
        assert!(
            pixmap.contains("64") && pixmap.contains("32"),
            "IconPixmap should contain 64px and 32px variants: {:.160}",
            pixmap
        );

        // Tooltip reflects the initial state.
        let tooltip = sni_property(&bus_name, "ToolTip").expect("read ToolTip");
        assert!(
            tooltip.contains("已停止"),
            "initial tooltip should carry the state tooltip: {:.200}",
            tooltip
        );

        // Menu: Show / Start Engine / mode submenu / Quit; Rule checked.
        let labels = Labels::detect();
        let layout = menu_layout(&bus_name).expect("read menu layout");
        for label in [
            labels.show,
            labels.toggle_start,
            labels.mode,
            labels.rule,
            labels.global,
            labels.direct,
            labels.quit,
        ] {
            assert!(
                layout.contains(label),
                "menu layout should contain {label:?}: {:.400}",
                layout
            );
        }
        assert_eq!(
            layout.matches("'toggle-state': <1>").count(),
            1,
            "exactly one proxy mode should be checked: {:.400}",
            layout
        );
        assert!(
            layout_label_is_checked(&layout, labels.rule),
            "Rule should be the checked mode: {:.400}",
            layout
        );

        // Left click on the icon -> Activate -> TrayEvent::Show.
        let activated = gdbus(&[
            "call",
            "--session",
            "--dest",
            &bus_name,
            "--object-path",
            "/StatusNotifierItem",
            "--method",
            "org.kde.StatusNotifierItem.Activate",
            "0",
            "0",
        ]);
        assert!(
            activated.is_some(),
            "StatusNotifierItem.Activate should succeed"
        );
        let event = events_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Activate should emit a TrayEvent");
        assert!(
            matches!(event, TrayEvent::Show),
            "left click should emit Show, got {event:?}"
        );

        // Update in place: tooltip, menu label (Stop Engine) and checked mode.
        handle.update(TrayState {
            running: true,
            mode: CoreMode::Global,
            tooltip: "FlClash RS · 运行中".to_string(),
            icon_png: None,
        });
        assert!(
            wait_until(Duration::from_secs(3), || {
                sni_property(&bus_name, "ToolTip")
                    .map(|tip| tip.contains("运行中"))
                    .unwrap_or(false)
            }),
            "ToolTip should update in place after handle.update"
        );
        assert!(
            wait_until(Duration::from_secs(3), || {
                menu_layout(&bus_name)
                    .map(|layout| {
                        layout.contains(labels.toggle_stop)
                            && layout.contains(&format!("'label': <'{}'>", labels.global))
                            && layout_label_is_checked(&layout, labels.global)
                    })
                    .unwrap_or(false)
            }),
            "menu should switch to Stop Engine and mark Global as the checked mode"
        );

        // Dropping the handle unregisters the item and releases the bus name.
        drop(handle);
        assert!(
            wait_until(Duration::from_secs(3), || !name_has_owner(
                DBUS_DEST, &bus_name
            )),
            "the tray bus name should be released when TrayHandle is dropped"
        );
        eprintln!(
            "[live-test] PASS: tray registered, served icon/tooltip/menu, emitted Show, updated in place and unregistered"
        );
    }

    /// Live test for the no-watcher path: a private session bus without a
    /// StatusNotifierWatcher must make `spawn_tray` return `None` quickly
    /// instead of blocking or panicking.
    #[test]
    #[ignore = "spawns a private dbus-daemon without a StatusNotifierWatcher to verify graceful degradation"]
    fn live_tray_returns_none_without_a_watcher() {
        if Command::new("dbus-daemon")
            .arg("--version")
            .output()
            .map(|out| !out.status.success())
            .unwrap_or(true)
        {
            eprintln!("[live-test] dbus-daemon is not installed; skipping");
            return;
        }
        let _lock = crate::system::test_support::env_lock();

        let output = Command::new("dbus-daemon")
            .args(["--session", "--print-address=1", "--print-pid=1", "--fork"])
            .output()
            .expect("run dbus-daemon");
        assert!(
            output.status.success(),
            "private dbus-daemon should start: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut lines = stdout.lines();
        let address = lines.next().expect("dbus address").trim().to_string();
        let daemon_pid: i32 = lines.next().expect("dbus pid").trim().parse().expect("pid");
        struct KillDaemon(i32);
        impl Drop for KillDaemon {
            fn drop(&mut self) {
                // SAFETY: plain kill(2) on the private daemon we just forked.
                unsafe {
                    libc::kill(self.0, libc::SIGTERM);
                }
            }
        }
        let _daemon = KillDaemon(daemon_pid);

        let saved = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);
        let (events_tx, _events_rx) = mpsc::channel::<TrayEvent>();
        let started = Instant::now();
        let handle = spawn_tray(events_tx, TrayState::default());
        let elapsed = started.elapsed();
        // Restore the environment before asserting so a failure cannot leak
        // the private bus address into other tests.
        match &saved {
            Some(value) => std::env::set_var("DBUS_SESSION_BUS_ADDRESS", value),
            None => std::env::remove_var("DBUS_SESSION_BUS_ADDRESS"),
        }

        assert!(
            handle.is_none(),
            "spawn_tray must return None when no StatusNotifierWatcher exists"
        );
        assert!(
            elapsed < Duration::from_secs(6),
            "spawn_tray must not block indefinitely without a watcher (took {elapsed:?})"
        );
        eprintln!("[live-test] PASS: no watcher -> spawn_tray returned None in {elapsed:?}");
    }
}
