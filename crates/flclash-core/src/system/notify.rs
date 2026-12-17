//! Best-effort desktop notifications.
//!
//! [`send`] is fire-and-forget: it spawns a short-lived detached thread so a
//! slow, missing or crashing notification daemon can never stall the GUI thread
//! or take the application down.

use std::path::PathBuf;

/// Show how long a notification should stay on screen (milliseconds).
const NOTIFICATION_TIMEOUT_MS: u32 = 4000;

/// Send a desktop notification (best effort).
///
/// Errors are logged to stderr and ignored; this function never panics and
/// returns immediately.
pub fn send(title: &str, body: &str) {
    let title = title.to_owned();
    let body = body.to_owned();
    let spawned = std::thread::Builder::new()
        .name("flclash-notify".to_owned())
        .spawn(move || {
            // `notify-rust` may panic on exotic D-Bus failures; never let that
            // escape the detached thread noisily.
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| show(&title, &body)));
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(err)) => eprintln!("[flclash] notification failed: {err}"),
                Err(_) => eprintln!("[flclash] notification panicked"),
            }
        });
    if let Err(err) = spawned {
        eprintln!("[flclash] could not start notification thread: {err}");
    }
}

fn show(title: &str, body: &str) -> Result<(), String> {
    let mut notification = notify_rust::Notification::new();
    notification
        .summary(title)
        .body(body)
        .appname("FlClash RS")
        .timeout(notify_rust::Timeout::Milliseconds(NOTIFICATION_TIMEOUT_MS));
    if let Some(icon) = icon_path() {
        if let Some(icon) = icon.to_str() {
            notification.icon(icon);
        }
    }
    notification
        .show()
        .map(|_| ())
        .map_err(|err| err.to_string())
}

/// Absolute path of the bundled application icon, when available.
fn icon_path() -> Option<PathBuf> {
    let dir = crate::paths::discover_assets()?;
    let icon = dir.join("images").join("icon.png");
    icon.is_file().then_some(icon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::test_support::env_lock;
    use std::time::Duration;

    /// Runs `f` with `DBUS_SESSION_BUS_ADDRESS` pointing at a nonexistent
    /// socket so notifications fail fast without popping up a real desktop
    /// notification, or touching a live session bus.
    fn with_broken_session_bus<T>(f: impl FnOnce() -> T) -> T {
        let previous = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        std::env::set_var(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/flclash-rs-test-bus",
        );
        let result = f();
        match previous {
            Some(value) => std::env::set_var("DBUS_SESSION_BUS_ADDRESS", value),
            None => std::env::remove_var("DBUS_SESSION_BUS_ADDRESS"),
        }
        result
    }

    #[test]
    fn show_returns_error_instead_of_panicking_without_a_session_bus() {
        let _guard = env_lock();
        with_broken_session_bus(|| {
            let started = std::time::Instant::now();
            let result = show("FlClash RS test", "notification test");
            let elapsed = started.elapsed();
            assert!(result.is_err(), "expected an error without a session bus");
            assert!(
                elapsed < Duration::from_secs(3),
                "show() blocked for {elapsed:?}"
            );
        });
    }

    #[test]
    fn send_returns_immediately_and_never_panics() {
        let _guard = env_lock();
        let started = std::time::Instant::now();
        with_broken_session_bus(|| {
            send("FlClash RS test", "notification test");
            // Keep the broken bus address in place while the detached thread
            // connects, so the test never reaches the real session bus.
            std::thread::sleep(Duration::from_millis(200));
        });
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "send() blocked for {elapsed:?}"
        );
    }

    #[test]
    fn send_accepts_empty_and_unicode_text() {
        let _guard = env_lock();
        with_broken_session_bus(|| {
            send("", "");
            send("FlClash 已启动", "系统代理已开启 ✓");
            std::thread::sleep(Duration::from_millis(200));
        });
    }

    #[test]
    fn icon_path_is_none_or_an_existing_file() {
        if let Some(path) = icon_path() {
            assert!(path.is_file(), "{} should exist", path.display());
        }
    }
}
