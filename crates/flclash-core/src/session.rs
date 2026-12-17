//! Desktop-session recovery when the GUI is launched through `sudo`.
//!
//! `sudo` resets the environment: `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`,
//! `WAYLAND_DISPLAY`/`DISPLAY` and `XAUTHORITY` are dropped and `HOME` becomes
//! `/root`. Running the whole app as root is the supported way to get TUN
//! working without a privileged helper, so when `geteuid() == 0` and
//! `SUDO_UID`/`SUDO_USER` are present we reconstruct the invoking user's
//! desktop-session environment from `/run/user/<uid>`:
//!
//! * `XDG_RUNTIME_DIR=/run/user/<uid>`
//! * `DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/<uid>/bus` (so the tray can
//!   reach the session bus again)
//! * `WAYLAND_DISPLAY=<wayland-N>` when the compositor socket exists
//! * `XAUTHORITY=/run/user/<uid>/.mutter-Xwaylandauth.*` and `DISPLAY=:0` for
//!   the X11/XWayland fallback
//!
//! Only variables that are unset/empty are filled in, so explicit values (for
//! example from `sudo -E`) are never overwritten. The root-owned data directory
//! under `/root` stays separate from the user's data; the first-run import is
//! pointed at the invoking user's FlClash data directory instead (see the
//! caller in `main.rs`).
//!
//! [`SIMULATE_ENV`] is an automation hook: setting it (together with
//! `SUDO_UID`/`SUDO_USER`) exercises the same recovery path without root so the
//! behaviour can be verified in CI or on a workstation.

use std::path::{Path, PathBuf};

/// Automation/test hook: simulate a `sudo`-launched root session without being
/// root. Only read when `SUDO_UID`/`SUDO_USER` are present as well.
pub const SIMULATE_ENV: &str = "FLCLASH_RS_SIMULATE_SUDO";

/// Environment variable `import.rs` honours to pick the FlClash source dir.
pub const SOURCE_DIR_ENV: &str = "FLCLASH_SOURCE_DIR";

/// Recovered identity and session environment of a `sudo` launch.
#[derive(Debug, Clone)]
pub struct SudoSession {
    /// Invoking user's uid (`SUDO_UID`).
    pub uid: u32,
    /// Invoking user's gid (`SUDO_GID`, defaults to `uid`).
    pub gid: u32,
    /// Invoking user's login name (`SUDO_USER` or resolved from `/etc/passwd`).
    pub user: String,
    /// Invoking user's home directory (resolved from `/etc/passwd`).
    pub home: PathBuf,
    /// `/run/user/<uid>` — the invoking user's runtime directory.
    pub runtime_dir: PathBuf,
    /// The invoking user's FlClash data directory, when it exists.
    pub source_dir: Option<PathBuf>,
    /// Environment variables recovered (name, value), in application order.
    pub applied: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    uid: u32,
    gid: u32,
    user: String,
}

fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name).ok().as_deref(),
        Some("1") | Some("true") | Some("yes") | Some("on")
    )
}

fn euid() -> u32 {
    // SAFETY: `geteuid(2)` is always safe and has no preconditions.
    unsafe { libc::geteuid() as u32 }
}

/// Whether this process should behave like a `sudo`-launched GUI session:
/// either it really runs as root, or the automation hook is enabled.
fn sudo_mode() -> bool {
    euid() == 0 || env_flag(SIMULATE_ENV)
}

/// True when the GUI is currently running as root on behalf of a regular user
/// (via `sudo`, or the [`SIMULATE_ENV`] automation hook). Used to keep
/// root-session side effects (autostart, instance lock) away from the user's
/// session and from root's login profile.
pub fn is_sudo_session() -> bool {
    sudo_mode() && identity_from_env(&env_getter()).is_some()
}

fn env_getter() -> impl Fn(&str) -> Option<String> {
    |key: &str| std::env::var(key).ok()
}

/// Parse the invoking user's identity from `SUDO_UID`/`SUDO_GID`/`SUDO_USER`
/// (falling back to `PKEXEC_UID`). Real root logins have no `SUDO_UID` and are
/// intentionally not treated as a sudo session.
fn identity_from_env(get: &dyn Fn(&str) -> Option<String>) -> Option<Identity> {
    let uid_value = get("SUDO_UID")
        .or_else(|| get("PKEXEC_UID"))
        .map(|v| v.trim().to_string())?;
    let uid: u32 = uid_value.parse().ok()?;
    if uid == 0 {
        return None;
    }
    let gid: u32 = get("SUDO_GID")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(uid);
    let user = get("SUDO_USER")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_default();
    let user = if user.is_empty() {
        // Resolve the login name from the passwd database when only the uid
        // was exported.
        match passwd_entry(&read_passwd(), "", uid) {
            Some((_, _, _, name)) => name,
            None => return None,
        }
    } else {
        user
    };
    Some(Identity { uid, gid, user })
}

fn read_passwd() -> String {
    std::fs::read_to_string("/etc/passwd").unwrap_or_default()
}

/// Find `(name, uid, home, ...)` in `/etc/passwd` content by name or uid.
/// Returns `(uid, gid, home, name)` for the matching entry.
fn passwd_entry(
    passwd: &str,
    user: &str,
    uid: u32,
) -> Option<(u32, u32, PathBuf, String)> {
    for line in passwd.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(':');
        let name = fields.next().unwrap_or("");
        let _password = fields.next();
        let uid_field = fields.next().unwrap_or("");
        let gid_field = fields.next().unwrap_or("");
        let _gecos = fields.next();
        let home_field = fields.next().unwrap_or("");
        let (Ok(entry_uid), Ok(entry_gid)) =
            (uid_field.parse::<u32>(), gid_field.parse::<u32>())
        else {
            continue;
        };
        let name_matches = !user.is_empty() && name == user;
        let uid_matches = user.is_empty() && entry_uid == uid;
        if (name_matches || uid_matches) && !home_field.is_empty() {
            return Some((
                entry_uid,
                entry_gid,
                PathBuf::from(home_field),
                name.to_string(),
            ));
        }
    }
    None
}

/// Resolve the invoking user's home directory: `/etc/passwd` first, then the
/// conventional `/home/<user>` when it exists.
fn resolve_home(user: &str, uid: u32) -> Option<PathBuf> {
    if let Some((_, _, home, _)) = passwd_entry(&read_passwd(), user, uid) {
        return Some(home);
    }
    let fallback = PathBuf::from("/home").join(user);
    fallback.is_dir().then_some(fallback)
}

/// Pure planning step behind [`recover_sudo_session`]: decide which session
/// environment variables to fill in.
///
/// * `is_root` — whether the process runs as root (or simulates it).
/// * `get` — environment lookup; values that are present and non-empty are kept.
/// * `runtime_dir` — the invoking user's runtime directory (`/run/user/<uid>`).
/// * `x11_dir` — X11 socket directory (`/tmp/.X11-unix`).
fn plan_session_env(
    is_root: bool,
    get: &dyn Fn(&str) -> Option<String>,
    runtime_dir: &Path,
    x11_dir: &Path,
) -> Vec<(String, String)> {
    if !is_root || !runtime_dir.is_dir() {
        return Vec::new();
    }
    let unset = |key: &str| get(key).map(|v| v.trim().is_empty()).unwrap_or(true);
    let mut out: Vec<(String, String)> = Vec::new();

    if unset("XDG_RUNTIME_DIR") {
        out.push((
            "XDG_RUNTIME_DIR".to_string(),
            runtime_dir.to_string_lossy().into_owned(),
        ));
    }

    let bus = runtime_dir.join("bus");
    if unset("DBUS_SESSION_BUS_ADDRESS") && bus.exists() {
        out.push((
            "DBUS_SESSION_BUS_ADDRESS".to_string(),
            format!("unix:path={}", bus.display()),
        ));
    }

    // Prefer the compositor's Wayland socket; it needs no X11 authority cookie,
    // which is the usual reason `sudo` runs fail to open a window.
    if unset("WAYLAND_DISPLAY") {
        if let Some(name) = find_wayland_socket(runtime_dir) {
            out.push(("WAYLAND_DISPLAY".to_string(), name));
        }
    }

    // X11/XWayland fallback: mutter writes its per-session cookie into the
    // runtime dir; without XAUTHORITY XOpenDisplay fails as root.
    if unset("XAUTHORITY") {
        if let Some(path) = find_xwayland_auth(runtime_dir) {
            out.push((
                "XAUTHORITY".to_string(),
                path.to_string_lossy().into_owned(),
            ));
        }
    }

    if unset("DISPLAY") && x11_dir.join("X0").exists() {
        out.push(("DISPLAY".to_string(), ":0".to_string()));
    }

    out
}

fn find_wayland_socket(runtime_dir: &Path) -> Option<String> {
    use std::os::unix::fs::FileTypeExt;
    let preferred = runtime_dir.join("wayland-0");
    if preferred.exists() {
        return Some("wayland-0".to_string());
    }
    let mut names: Vec<String> = std::fs::read_dir(runtime_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("wayland-") || name.ends_with(".lock") {
                return None;
            }
            let file_type = entry.file_type().ok()?;
            file_type.is_socket().then_some(name)
        })
        .collect();
    names.sort();
    names.into_iter().next()
}

fn find_xwayland_auth(runtime_dir: &Path) -> Option<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(runtime_dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_auth =
                name.starts_with(".mutter-Xwaylandauth") || name == "Xauthority";
            is_auth.then(|| entry.path())
        })
        .collect();
    paths.sort();
    paths.into_iter().next()
}

/// Recover the invoking user's desktop-session environment when launched
/// through `sudo`. Returns `None` for normal (non-root) runs and for real root
/// logins without `SUDO_UID`. On success the recovered variables are written
/// into the process environment before `Paths::discover` runs.
pub fn recover_sudo_session() -> Option<SudoSession> {
    if !sudo_mode() {
        return None;
    }
    let get = env_getter();
    let identity = identity_from_env(&get)?;
    let home = resolve_home(&identity.user, identity.uid)?;
    let runtime_dir = PathBuf::from(format!("/run/user/{}", identity.uid));
    let applied = plan_session_env(
        true,
        &get,
        &runtime_dir,
        Path::new("/tmp/.X11-unix"),
    );
    for (key, value) in &applied {
        std::env::set_var(key, value);
    }
    let source_candidate = home.join(".local/share").join("com.follow.clash");
    let source_dir = source_candidate.is_dir().then_some(source_candidate);
    Some(SudoSession {
        uid: identity.uid,
        gid: identity.gid,
        user: identity.user,
        home,
        runtime_dir,
        source_dir,
        applied,
    })
}

/// Fingerprint of the resolved user's FlClash data directory used for the
/// first-run import hint (kept public so callers can log it).
pub fn sudo_source_dir(session: &SudoSession) -> Option<PathBuf> {
    session.source_dir.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key: &str| {
            owned
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        }
    }

    fn fake_session_dirs(root: &Path) -> (PathBuf, PathBuf) {
        let runtime = root.join("run-user");
        let x11 = root.join("x11");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(&x11).unwrap();
        std::fs::write(runtime.join("bus"), b"").unwrap();
        std::fs::write(runtime.join("wayland-0"), b"").unwrap();
        std::fs::write(runtime.join("wayland-0.lock"), b"").unwrap();
        std::fs::write(runtime.join(".mutter-Xwaylandauth.ABC123"), b"cookie").unwrap();
        std::fs::write(x11.join("X0"), b"").unwrap();
        (runtime, x11)
    }

    #[test]
    fn identity_parses_sudo_uid_user_and_gid() {
        let get = env_from(&[
            ("SUDO_UID", "1000"),
            ("SUDO_GID", "1000"),
            ("SUDO_USER", "chanlim"),
        ]);
        let id = identity_from_env(&get).expect("identity");
        assert_eq!(
            id,
            Identity {
                uid: 1000,
                gid: 1000,
                user: "chanlim".to_string(),
            }
        );
    }

    #[test]
    fn identity_defaults_gid_to_uid_and_accepts_pkexec() {
        let get = env_from(&[("PKEXEC_UID", "1001"), ("SUDO_USER", "alice")]);
        let id = identity_from_env(&get).expect("identity");
        assert_eq!(id.uid, 1001);
        assert_eq!(id.gid, 1001);
        assert_eq!(id.user, "alice");
    }

    #[test]
    fn identity_rejects_missing_or_zero_uid() {
        assert!(identity_from_env(&env_from(&[])).is_none());
        assert!(identity_from_env(&env_from(&[("SUDO_UID", "0")])).is_none());
        assert!(identity_from_env(&env_from(&[("SUDO_UID", "not-a-number")])).is_none());
    }

    #[test]
    fn passwd_entry_matches_by_name_or_uid() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\n\
                      chanlim:x:1000:1000:Chanlim:/home/chanlim:/bin/bash\n\
                      bad line without colons\n";
        let (uid, gid, home, name) =
            passwd_entry(passwd, "chanlim", 0).expect("by name");
        assert_eq!((uid, gid, home, name), (1000, 1000, PathBuf::from("/home/chanlim"), "chanlim".to_string()));
        let (uid, gid, home, name) =
            passwd_entry(passwd, "", 1000).expect("by uid");
        assert_eq!((uid, gid, home, name), (1000, 1000, PathBuf::from("/home/chanlim"), "chanlim".to_string()));
        assert!(passwd_entry(passwd, "nobody", 0).is_none());
    }

    #[test]
    fn plan_recovers_all_session_variables() {
        let tmp = tempfile::tempdir().unwrap();
        let (runtime, x11) = fake_session_dirs(tmp.path());
        let get = env_from(&[]);
        let plan = plan_session_env(true, &get, &runtime, &x11);
        let value = |key: &str| {
            plan.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(value("XDG_RUNTIME_DIR"), Some(runtime.to_str().unwrap()));
        assert_eq!(
            value("DBUS_SESSION_BUS_ADDRESS"),
            Some(format!("unix:path={}", runtime.join("bus").display()).as_str())
        );
        assert_eq!(value("WAYLAND_DISPLAY"), Some("wayland-0"));
        assert_eq!(
            value("XAUTHORITY"),
            Some(runtime.join(".mutter-Xwaylandauth.ABC123").to_str().unwrap())
        );
        assert_eq!(value("DISPLAY"), Some(":0"));
        assert_eq!(plan.len(), 5);
    }

    #[test]
    fn plan_keeps_explicitly_provided_values() {
        let tmp = tempfile::tempdir().unwrap();
        let (runtime, x11) = fake_session_dirs(tmp.path());
        let get = env_from(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/custom/bus"),
            ("WAYLAND_DISPLAY", "wayland-9"),
            ("XAUTHORITY", "/home/u/.Xauthority"),
            ("DISPLAY", ":1"),
        ]);
        let plan = plan_session_env(true, &get, &runtime, &x11);
        assert!(plan.is_empty(), "explicit env must not be overwritten: {plan:?}");
    }

    #[test]
    fn plan_falls_back_to_x11_when_wayland_is_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("run-user");
        let x11 = tmp.path().join("x11");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(&x11).unwrap();
        std::fs::write(runtime.join("bus"), b"").unwrap();
        std::fs::write(x11.join("X0"), b"").unwrap();
        let get = env_from(&[]);
        let plan = plan_session_env(true, &get, &runtime, &x11);
        let keys: Vec<&str> = plan.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"DISPLAY"));
        assert!(!keys.contains(&"WAYLAND_DISPLAY"));
        assert!(!keys.contains(&"XAUTHORITY"));
    }

    #[test]
    fn plan_is_empty_when_not_root_or_runtime_dir_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let (runtime, x11) = fake_session_dirs(tmp.path());
        let get = env_from(&[]);
        assert!(plan_session_env(false, &get, &runtime, &x11).is_empty());
        let missing = tmp.path().join("does-not-exist");
        assert!(plan_session_env(true, &get, &missing, &x11).is_empty());
    }

    #[test]
    fn wayland_socket_prefers_wayland_zero_and_ignores_lock_files() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path();
        let _sock0 = std::os::unix::net::UnixListener::bind(runtime.join("wayland-0")).unwrap();
        let _sock1 = std::os::unix::net::UnixListener::bind(runtime.join("wayland-1")).unwrap();
        std::fs::write(runtime.join("wayland-1.lock"), b"").unwrap();
        assert_eq!(find_wayland_socket(runtime).as_deref(), Some("wayland-0"));

        let tmp2 = tempfile::tempdir().unwrap();
        let runtime2 = tmp2.path();
        std::fs::write(runtime2.join("wayland-2.lock"), b"").unwrap();
        let _sock2 = std::os::unix::net::UnixListener::bind(runtime2.join("wayland-2")).unwrap();
        assert_eq!(find_wayland_socket(runtime2).as_deref(), Some("wayland-2"));
    }
}
