//! Desktop system integration: tray icon, system proxy, autostart, single
//! instance, notifications and runtime privilege detection.
//!
//! Owner: core-system (C). Implements `docs/CONTRACTS.md` §4.3.
//!
//! All modules are best-effort by design: a missing desktop environment must
//! never crash or block the application. Every public entry point is safe to
//! call from the GUI thread; slow or fallible work (D-Bus, gsettings,
//! notifications) either runs on a worker thread or fails fast.

pub mod autostart;
pub mod notify;
pub mod privilege;
pub mod single_instance;
pub mod system_proxy;
pub mod tray;

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Mutex, MutexGuard, OnceLock};

    /// Serializes tests that mutate process-wide environment variables
    /// (`XDG_CONFIG_HOME`, `XDG_RUNTIME_DIR`, `HOME`, `DBUS_SESSION_BUS_ADDRESS`).
    pub(crate) fn env_lock() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
