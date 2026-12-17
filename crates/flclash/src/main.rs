//! FlClash RS — desktop application entry point.
//!
//! Loads configuration, imports data from an existing FlClash installation on
//! first run, enforces single-instance behaviour, starts the engine facade and
//! launches the egui UI.
//!
//! Verification hooks (see docs/CONTRACTS.md §5.3):
//! * `--data-dir <DIR>` — isolated data directory (also isolates lock/socket).
//! * `--minimized` — start in the tray (window becomes visible if no tray).
//! * `--screenshot [DIR]` — run the built-in page tour and save PNGs (default
//!   `docs/screenshots`). Implies `--demo` automation; exits when done.
//! * `--demo <FILE>` — run a scripted demo (see demo.rs) with optional
//!   `--screenshot <DIR>` (otherwise `<demo-dir>/screenshots`).

use std::path::PathBuf;
use std::sync::Arc;

use flclash_core::engine::Engine;
use flclash_core::paths::Paths;
use flclash_core::store::Store;
use flclash_core::system::single_instance;
use flclash_gui::app::{window_icon, App, AppOptions};
use flclash_gui::demo;

struct Cli {
    data_dir: Option<PathBuf>,
    minimized: bool,
    screenshot_dir: Option<PathBuf>,
    demo: Option<PathBuf>,
    version: bool,
    help: bool,
}

fn parse_args() -> Cli {
    let mut cli = Cli {
        data_dir: None,
        minimized: false,
        screenshot_dir: None,
        demo: None,
        version: false,
        help: false,
    };
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => cli.data_dir = args.next().map(PathBuf::from),
            "--minimized" => cli.minimized = true,
            "--screenshot" => {
                let value = args.peek().filter(|a| !a.starts_with('-')).cloned();
                if value.is_some() {
                    args.next();
                }
                cli.screenshot_dir = Some(
                    value
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from(demo::DEFAULT_SCREENSHOT_DIR)),
                );
            }
            "--demo" => cli.demo = args.next().map(PathBuf::from),
            "--version" | "-V" => cli.version = true,
            "--help" | "-h" => cli.help = true,
            other => eprintln!("[flclash-rs] unknown argument: {other}"),
        }
    }
    cli
}

fn main() -> eframe::Result {
    let cli = parse_args();
    if cli.version {
        println!("flclash-rs {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if cli.help {
        println!(
            "FlClash RS {}\n\nUsage: flclash-rs [OPTIONS]\n\nOptions:\n  --data-dir <DIR>      Use a custom data directory (default ~/.local/share/flclash-rs)\n  --minimized           Start minimized to the system tray\n  --screenshot [DIR]    Render an automated page tour and save PNGs (default docs/screenshots)\n  --demo <FILE>         Run a scripted demo (built-in tour if FILE is not a script path)\n  -V, --version         Print version\n  -h, --help            Print help\n\nEnvironment:\n  FLCLASH_RS_CORE        Path to the concord core binary\n  FLCLASH_RS_DATA_DIR    Data directory (same as --data-dir)\n  FLCLASH_RS_ASSETS      Directory holding data/ fonts/ images/\n  FLCLASH_SOURCE_DIR     FlClash data dir to import on first run\n  FLCLASH_RS_SIMULATE_SUDO  Automation hook: exercise the sudo-session recovery path without root\n  FLCLASH_RS_NATIVE_WAYLAND  Keep the native Wayland backend (no X11/XWayland); hiding to tray is unavailable there\n\nNotes:\n  `sudo ./flclash-rs` (root, for TUN) recovers the invoking user's desktop\n  session environment (D-Bus, Wayland/X11, runtime dir) and imports from that\n  user's FlClash data directory on first run; data stays under /root.\n",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }

    // `sudo ./flclash-rs` resets the environment (XDG_RUNTIME_DIR, the D-Bus
    // session bus, WAYLAND_DISPLAY/DISPLAY, XAUTHORITY) and switches HOME to
    // /root. Running the GUI as root is the supported way to enable TUN without
    // a privileged helper, so recover the invoking user's desktop session
    // before any display/path decision is made.
    let sudo_session = flclash_core::session::recover_sudo_session();
    if let Some(session) = &sudo_session {
        let keys: Vec<&str> = session.applied.iter().map(|(key, _)| key.as_str()).collect();
        if keys.is_empty() {
            eprintln!(
                "[flclash-rs] running as root via sudo for user {} (uid {}): no desktop session found under /run/user/{}; pass the display variables explicitly (e.g. `sudo -E ./flclash-rs`)",
                session.user, session.uid, session.uid
            );
        } else {
            eprintln!(
                "[flclash-rs] running as root via sudo for user {} (uid {}): recovered session env [{}]",
                session.user,
                session.uid,
                keys.join(", ")
            );
        }
        if std::env::var_os("HOME")
            .map(|home| home.as_os_str() != std::ffi::OsStr::new("/root"))
            .unwrap_or(false)
        {
            eprintln!(
                "[flclash-rs] note: HOME is not /root; files written as root will be owned by root (plain `sudo ./flclash-rs` keeps data under /root)"
            );
        }
    }

    let automation_requested = cli.screenshot_dir.is_some() || cli.demo.is_some();

    // Prefer X11/XWayland whenever a DISPLAY is available. Automated runs need
    // every frame painted, even when the desktop is locked or the window is
    // occluded (Wayland compositors withhold frame callbacks for occluded
    // windows). Interactive runs need X11 for window hide/restore too: winit's
    // Wayland backend cannot hide a window, so close-to-tray and `--minimized`
    // would do nothing, and it cannot unminimize or focus the window either.
    // `FLCLASH_RS_NATIVE_WAYLAND=1` keeps the native Wayland backend.
    let force_wayland = std::env::var_os("FLCLASH_RS_NATIVE_WAYLAND").is_some();
    if std::env::var_os("DISPLAY").is_some() && !force_wayland {
        let had_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some()
            || std::env::var_os("WAYLAND_SOCKET").is_some();
        if had_wayland {
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::remove_var("WAYLAND_SOCKET");
            if automation_requested {
                eprintln!("[flclash-rs] automation: preferring X11/XWayland backend for reliable frames");
            } else {
                eprintln!(
                    "[flclash-rs] using X11/XWayland backend (Wayland cannot hide/restore windows; set FLCLASH_RS_NATIVE_WAYLAND=1 to force native Wayland)"
                );
            }
        }
    }

    let mut paths = Paths::discover();
    if let Some(dir) = cli.data_dir {
        paths = paths.with_data_dir(dir);
    }
    if let Err(e) = paths.ensure_dirs() {
        eprintln!("[flclash-rs] failed to create data directories: {e}");
    }
    paths.ensure_geo();

    // Under sudo the data directory belongs to root (/root/.local/share/flclash-rs,
    // separate from the invoking user's own data). On a root data directory
    // without profiles, import from that user's FlClash data directory so the
    // root session starts with the same profiles and settings.
    if let Some(session) = &sudo_session {
        // Keep the root session's core socket inside root's data directory.
        // The default runtime-dir socket is shared with a normal-user
        // instance, and root would otherwise create a root-owned socket in
        // the invoking user's runtime directory.
        paths.socket_path = paths.data_dir.join("core.sock");
        let root_has_flclash = paths.flclash_data_dir.is_some();
        let explicit_source =
            std::env::var_os(flclash_core::session::SOURCE_DIR_ENV).is_some();
        if !root_has_flclash && !explicit_source {
            if let Some(source) = &session.source_dir {
                std::env::set_var(flclash_core::session::SOURCE_DIR_ENV, source);
                eprintln!(
                    "[flclash-rs] importing FlClash data from {} (invoking user {})",
                    source.display(),
                    session.user
                );
            }
        }
    }

    // Single-instance guard: second launch signals the running instance to show
    // its window and exits. Automation runs are exempt so the screenshot tour
    // can run next to a normal instance (and never leak a lock file). A root
    // (sudo) session also keeps its lock/socket inside root's data directory so
    // it never collides with a normal-user instance holding the runtime-dir lock.
    let (instance, signal) = if automation_requested {
        (None, None)
    } else {
        let isolated = paths.data_dir != Paths::discover().data_dir
            || sudo_session.is_some();
        let (lock_path, sock_path) = if isolated {
            (
                paths.data_dir.join("gui.lock"),
                paths.data_dir.join("gui.sock"),
            )
        } else {
            single_instance::default_paths(&paths)
        };
        let instance = match single_instance::try_acquire(&lock_path) {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => {
                let _ = single_instance::signal_existing(&sock_path);
                eprintln!("[flclash-rs] another instance is already running; signalled it to show");
                return Ok(());
            }
            Err(e) => {
                eprintln!("[flclash-rs] single-instance lock failed: {e}");
                None
            }
        };
        let signal = match single_instance::SignalListener::bind(&sock_path) {
            Ok(listener) => Some(listener),
            Err(e) => {
                eprintln!("[flclash-rs] single-instance listener unavailable: {e}");
                None
            }
        };
        (instance, signal)
    };

    let store = match Store::open(&paths.database_path) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("[flclash-rs] failed to open database: {e}");
            std::process::exit(1);
        }
    };

    // First-run import from the original FlClash data directory. A root (sudo)
    // data directory that has no profiles yet also counts as first-run, so an
    // earlier empty sudo launch (which may have stored default settings only)
    // does not prevent the import from the invoking user's FlClash data.
    let first_run = match store.is_first_run() {
        Ok(first) => first,
        Err(e) => {
            eprintln!("[flclash-rs] failed to read state: {e}");
            false
        }
    };
    let sudo_import = sudo_session.is_some()
        && store
            .list_profiles()
            .map(|profiles| profiles.is_empty())
            .unwrap_or(false);
    if first_run || sudo_import {
        match flclash_core::import::import_from_flclash_with(&paths, &store, sudo_import) {
            Ok(report) if report.profiles_imported > 0 => {
                eprintln!(
                    "[flclash-rs] imported {} profile(s) and settings from FlClash",
                    report.profiles_imported
                );
            }
            Ok(_) => {}
            Err(e) => eprintln!("[flclash-rs] import failed: {e}"),
        }
    }

    let engine = Arc::new(Engine::new(paths.clone(), store.clone()));

    // Start hidden only when the user asked for it and we are not automating.
    // If no tray is available the shell shows the window on the first tick.
    let start_hidden = cli.minimized && !automation_requested;
    let options = AppOptions {
        screenshot_dir: cli.screenshot_dir,
        demo: cli.demo,
        minimized: start_hidden,
        instance,
        signal,
    };

    if std::env::var_os("WAYLAND_DISPLAY").is_none()
        && std::env::var_os("DISPLAY").is_none()
    {
        eprintln!(
            "[flclash-rs] no graphical display detected (WAYLAND_DISPLAY and DISPLAY are both unset); run this inside your desktop session, or with `sudo ./flclash-rs` so the session environment is recovered"
        );
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1280.0, 860.0])
        .with_min_inner_size([1120.0, 720.0])
        .with_title("FlClash RS")
        .with_app_id("flclash-rs")
        .with_decorations(false)
        .with_visible(!start_hidden);
    if let Some(icon) = window_icon(&paths) {
        viewport = viewport.with_icon(icon);
    }
    let native_options = eframe::NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    let engine_bg = engine.clone();
    let store_bg = store.clone();
    let result = eframe::run_native(
        "FlClash RS",
        native_options,
        Box::new(move |cc| {
            let app = App::new(cc, paths, store_bg, engine_bg, options);
            Ok(Box::new(app))
        }),
    );
    if let Err(err) = &result {
        eprintln!("[flclash-rs] failed to start the GUI: {err}");
        eprintln!(
            "[flclash-rs] hint: run it from your desktop session; for TUN privileges use `sudo ./flclash-rs` (the invoking user's desktop session is recovered automatically) or `sudo -E ./flclash-rs`"
        );
    }
    result
}

use eframe::egui;
