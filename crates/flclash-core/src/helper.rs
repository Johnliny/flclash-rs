//! Host-side view of the privileged helper (TUN) service.
//!
//! The desktop app stays unprivileged. To let the Concord core open TUN
//! devices, the user installs `flclash-rs-helper` as a systemd system service
//! (through `pkexec`/`sudo`, initiated from the TUN settings page). The helper
//! daemon runs as root, accepts local requests only from the user who
//! installed it, and starts the core with a real-UID/effective-root split.
//!
//! This module answers three questions for the rest of the app:
//! * is the helper installed / reachable / pinned to the same core binary
//!   ([`status`], [`HelperStatus`], [`HelperState`]);
//! * where are the helper binary, socket and unit file
//!   ([`discover_helper_bin`], [`socket_path`], [`unit_path`]);
//! * how to install or uninstall it ([`install`], [`uninstall`]).
//!
//! [`socket_path`], [`unit_path`] and [`discover_helper_bin`] honour
//! `FLCLASH_RS_HELPER_SOCKET`, `FLCLASH_RS_HELPER_UNIT` and
//! `FLCLASH_RS_HELPER` overrides so tests and development builds can point at
//! a scratch helper without touching the system service.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use flclash_helper::client::HelperClient;
use flclash_helper::protocol::{
    HELPER_BIN_NAME, HELPER_SOCKET_PATH, HELPER_UNIT_PATH, HELPER_PROTOCOL_VERSION,
    validate_address,
};
use sha2::{Digest, Sha256};

/// Override the helper socket path (tests / development).
pub const HELPER_SOCKET_ENV: &str = "FLCLASH_RS_HELPER_SOCKET";
/// Override the systemd unit path used for installed-state detection.
pub const HELPER_UNIT_ENV: &str = "FLCLASH_RS_HELPER_UNIT";
/// Override the helper executable path.
pub const HELPER_BIN_ENV: &str = "FLCLASH_RS_HELPER";
/// Replace the elevation command (`pkexec` / `sudo -n`) with a custom program.
/// Used by tests and headless development setups; receives `<helper> <cmd>`.
pub const HELPER_ELEVATE_ENV: &str = "FLCLASH_RS_HELPER_ELEVATE";

/// How long `status()` waits for the helper to answer `ping`.
const PING_TIMEOUT: Duration = Duration::from_millis(400);

/// State of the privileged helper service as seen by the unprivileged host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperState {
    /// No unit file and no socket: the helper was never installed.
    NotInstalled,
    /// A unit file and/or socket exists, but the helper is not answering.
    InstalledNotRunning,
    /// The helper answers, but is pinned to a different core binary than the
    /// one this host would run (e.g. dev build vs installed package).
    CoreMismatch { helper: String, host: String },
    /// The helper is running and pinned to the same core binary as the host.
    Running,
}

impl HelperState {
    /// Stable machine-readable identifier (useful for tests / diagnostics).
    pub fn id(&self) -> &'static str {
        match self {
            HelperState::NotInstalled => "not_installed",
            HelperState::InstalledNotRunning => "installed_not_running",
            HelperState::CoreMismatch { .. } => "core_mismatch",
            HelperState::Running => "running",
        }
    }
}

/// Snapshot of helper installation + readiness, rendered by the TUN settings
/// page and consulted before starting the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperStatus {
    pub state: HelperState,
    /// Helper socket path (`/run/flclash-rs/helper.sock` unless overridden).
    pub socket: PathBuf,
    /// systemd unit path (`/etc/systemd/system/flclash-rs-helper.service`).
    pub unit: PathBuf,
    /// Whether the systemd unit file exists.
    pub installed: bool,
    /// Whether the socket file exists.
    pub socket_present: bool,
    /// Helper executable discovered on this system, if any.
    pub helper_bin: Option<PathBuf>,
    /// Core binary this host would spawn.
    pub host_core: Option<PathBuf>,
    /// SHA-256 (hex) of [`Self::host_core`].
    pub host_core_sha256: Option<String>,
    /// Core SHA-256 the helper is pinned to (from `ping`), when reachable.
    pub helper_core_sha256: Option<String>,
    /// Helper version reported by `ping`, when reachable.
    pub helper_version: Option<String>,
    /// Why the helper could not be reached, when applicable.
    pub last_error: Option<String>,
}

impl Default for HelperStatus {
    fn default() -> Self {
        Self {
            state: HelperState::NotInstalled,
            socket: PathBuf::new(),
            unit: PathBuf::new(),
            installed: false,
            socket_present: false,
            helper_bin: None,
            host_core: None,
            host_core_sha256: None,
            helper_core_sha256: None,
            helper_version: None,
            last_error: None,
        }
    }
}

impl HelperStatus {
    /// True when the helper is running and pinned to the host's core binary;
    /// only then should the engine delegate core startup to it.
    pub fn can_use(&self) -> bool {
        matches!(self.state, HelperState::Running)
    }
}

/// Effective user id of this process.
pub fn current_uid() -> u32 {
    // SAFETY: `getuid` takes no arguments and cannot fail.
    unsafe { libc::getuid() }
}

/// Effective group id of this process.
pub fn current_gid() -> u32 {
    // SAFETY: `getgid` takes no arguments and cannot fail.
    unsafe { libc::getgid() }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Helper socket path, honouring [`HELPER_SOCKET_ENV`].
pub fn socket_path() -> PathBuf {
    env_path(HELPER_SOCKET_ENV).unwrap_or_else(|| PathBuf::from(HELPER_SOCKET_PATH))
}

/// systemd unit path, honouring [`HELPER_UNIT_ENV`].
pub fn unit_path() -> PathBuf {
    env_path(HELPER_UNIT_ENV).unwrap_or_else(|| PathBuf::from(HELPER_UNIT_PATH))
}

/// Whether `socket` is a listen address the helper accepts for this user
/// (`/run/user/<uid>/flclash-rs-core*.sock`).
///
/// When the host socket lives elsewhere (the `<data_dir>/core.sock` fallback
/// used without `XDG_RUNTIME_DIR`, or a `--data-dir` socket with a different
/// runtime dir), the helper rejects `POST /start`, so a running direct core
/// must not be restarted in an attempt to switch it to helper-managed startup.
pub fn address_supported(socket: &Path) -> bool {
    validate_address(&socket.to_string_lossy(), current_uid()).is_ok()
}

/// Locate the helper executable. Order: [`HELPER_BIN_ENV`], next to the app
/// binary, `../lib/flclash-rs/` (deb layout), then the repo `target/` dirs.
pub fn discover_helper_bin() -> Option<PathBuf> {
    if let Some(bin) = env_path(HELPER_BIN_ENV) {
        if bin.is_file() {
            return Some(bin);
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        let exe = exe.canonicalize().unwrap_or(exe);
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(HELPER_BIN_NAME));
            candidates.push(dir.join("../lib/flclash-rs").join(HELPER_BIN_NAME));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent().and_then(|d| d.parent()) {
            candidates.push(dir.join("debug").join(HELPER_BIN_NAME));
            candidates.push(dir.join("release").join(HELPER_BIN_NAME));
        }
    }
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.."));
    candidates.push(repo_root.join("target/debug").join(HELPER_BIN_NAME));
    candidates.push(repo_root.join("target/release").join(HELPER_BIN_NAME));
    candidates.into_iter().find(|p| p.is_file())
}

/// SHA-256 of a file as lowercase hex, streaming in 64 KiB chunks.
pub fn sha256_file(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Some(hex::encode(hasher.finalize()))
}

/// Cached [`sha256_file`] keyed by `(path, len, mtime)`: the release core is
/// tens of megabytes and `status()` is polled while the app runs.
pub fn sha256_file_cached(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    let key = (
        path.to_path_buf(),
        meta.len(),
        (meta.mtime(), meta.mtime_nsec()),
    );
    static CACHE: OnceLock<Mutex<Vec<((PathBuf, u64, (i64, i64)), String)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, sha)) = guard.iter().find(|(k, _)| *k == key) {
            return Some(sha.clone());
        }
    }
    let sha = sha256_file(path)?;
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.push((key, sha.clone()));
    if guard.len() > 8 {
        guard.remove(0);
    }
    Some(sha)
}

/// Query the helper service. Never blocks longer than [`PING_TIMEOUT`] and
/// never panics; safe to call from the UI while the helper is absent.
pub fn status() -> HelperStatus {
    let socket = socket_path();
    let unit = unit_path();
    let socket_present = socket.exists();
    let installed = unit.exists();
    let host_core = crate::paths::discover_core_bin();
    let host_core_sha256 = host_core.as_deref().and_then(sha256_file_cached);
    let helper_bin = discover_helper_bin();

    let mut status = HelperStatus {
        state: if installed || socket_present {
            HelperState::InstalledNotRunning
        } else {
            HelperState::NotInstalled
        },
        socket: socket.clone(),
        unit,
        installed,
        socket_present,
        helper_bin,
        host_core,
        host_core_sha256: host_core_sha256.clone(),
        helper_core_sha256: None,
        helper_version: None,
        last_error: None,
    };

    if !socket_present {
        if installed {
            status.last_error = Some("helper socket is missing (service not running)".into());
        }
        return status;
    }

    match HelperClient::new(&socket).ping(PING_TIMEOUT) {
        Ok(ping) => {
            status.helper_core_sha256 = Some(ping.core_sha256.clone());
            status.helper_version = Some(ping.version.clone());
            let same_core = host_core_sha256
                .as_deref()
                .map(|host| host == ping.core_sha256)
                .unwrap_or(false);
            if ping.protocol != HELPER_PROTOCOL_VERSION {
                status.state = HelperState::CoreMismatch {
                    helper: format!("protocol {}", ping.protocol),
                    host: format!("protocol {HELPER_PROTOCOL_VERSION}"),
                };
            } else if same_core {
                status.state = HelperState::Running;
            } else {
                status.state = HelperState::CoreMismatch {
                    helper: ping.core_sha256,
                    host: host_core_sha256.clone().unwrap_or_default(),
                };
            }
        }
        Err(err) => {
            status.state = if installed || socket_present {
                HelperState::InstalledNotRunning
            } else {
                HelperState::NotInstalled
            };
            status.last_error = Some(err.to_string());
        }
    }
    status
}

fn describe_output(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    match (stdout.is_empty(), stderr.is_empty()) {
        (false, false) => format!("{stderr} ({stdout})"),
        (false, true) => stdout,
        (true, false) => stderr,
        (true, true) => format!("退出码 {:?}", output.status.code()),
    }
}

/// Run `helper_bin <subcommand>` through the available elevation mechanism.
///
/// Order: [`HELPER_ELEVATE_ENV`] override, `pkexec`, then `sudo -n`. When all
/// fail the error explains what happened and prints the exact terminal command
/// the user can run instead.
fn run_elevated(helper_bin: &Path, subcommand: &str) -> Result<String, String> {
    let manual_hint = format!(
        "请在终端运行：sudo {} {subcommand}",
        helper_bin.display()
    );
    let finish = |output: std::process::Output| -> Result<String, String> {
        if output.status.success() {
            Ok(describe_output(&output))
        } else {
            Err(format!("{}；{}", describe_output(&output), manual_hint))
        }
    };

    if let Some(custom) = env_path(HELPER_ELEVATE_ENV) {
        let output = Command::new(&custom)
            .arg(helper_bin)
            .arg(subcommand)
            .output()
            .map_err(|e| format!("无法运行 {}: {e}；{manual_hint}", custom.display()))?;
        return finish(output);
    }

    match Command::new("pkexec")
        .arg(helper_bin)
        .arg(subcommand)
        .output()
    {
        Ok(output) => {
            if output.status.success() {
                return Ok(describe_output(&output));
            }
            // 126 = authorization dialog dismissed / not authorized; 127 = no
            // polkit agent. Fall back to non-interactive sudo for either.
            let code = output.status.code().unwrap_or(-1);
            if code != 126 && code != 127 {
                return Err(format!("{}；{manual_hint}", describe_output(&output)));
            }
        }
        Err(_) => {
            // pkexec is not installed: try sudo next.
        }
    }

    match Command::new("sudo")
        .arg("-n")
        .arg("--")
        .arg(helper_bin)
        .arg(subcommand)
        .output()
    {
        Ok(output) => {
            if output.status.success() {
                Ok(describe_output(&output))
            } else {
                Err(format!("{}；{manual_hint}", describe_output(&output)))
            }
        }
        Err(e) => Err(format!("无法运行 sudo: {e}；{manual_hint}")),
    }
}

/// Install the helper systemd service, asking for administrator authorization
/// through `pkexec` (falling back to `sudo -n`). Blocks until the elevation
/// command finishes; call from a background thread.
pub fn install(helper_bin: &Path) -> Result<String, String> {
    if !helper_bin.is_file() {
        return Err(format!(
            "未找到特权服务程序：{}",
            helper_bin.display()
        ));
    }
    run_elevated(helper_bin, "install")
}

/// Uninstall the helper systemd service. Blocks like [`install`].
pub fn uninstall(helper_bin: &Path) -> Result<String, String> {
    if !helper_bin.is_file() {
        return Err(format!(
            "未找到特权服务程序：{}",
            helper_bin.display()
        ));
    }
    run_elevated(helper_bin, "uninstall")
}

#[cfg(test)]
mod tests {
    use super::*;
    use flclash_helper::client::HelperClientError;
    use std::os::unix::fs::PermissionsExt;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn sha256_matches_known_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(
            sha256_file(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let abc = dir.path().join("abc");
        std::fs::write(&abc, b"abc").unwrap();
        assert_eq!(
            sha256_file(&abc).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Cached variant returns the same digest and notices content changes.
        assert_eq!(sha256_file_cached(&abc).unwrap(), sha256_file(&abc).unwrap());
        std::fs::write(&abc, b"abcd").unwrap();
        assert_ne!(sha256_file_cached(&abc).unwrap(), sha256_file(&empty).unwrap());
    }

    #[test]
    fn path_overrides_are_honoured() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old_socket = std::env::var_os(HELPER_SOCKET_ENV);
        let old_unit = std::env::var_os(HELPER_UNIT_ENV);
        std::env::set_var(HELPER_SOCKET_ENV, "/tmp/custom-helper.sock");
        std::env::set_var(HELPER_UNIT_ENV, "/tmp/custom-helper.service");
        assert_eq!(socket_path(), PathBuf::from("/tmp/custom-helper.sock"));
        assert_eq!(unit_path(), PathBuf::from("/tmp/custom-helper.service"));
        match old_socket {
            Some(v) => std::env::set_var(HELPER_SOCKET_ENV, v),
            None => std::env::remove_var(HELPER_SOCKET_ENV),
        }
        match old_unit {
            Some(v) => std::env::set_var(HELPER_UNIT_ENV, v),
            None => std::env::remove_var(HELPER_UNIT_ENV),
        }
    }

    #[test]
    fn status_distinguishes_not_installed_and_installed_without_socket() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("helper.sock");
        let unit = dir.path().join("flclash-rs-helper.service");
        let old_socket = std::env::var_os(HELPER_SOCKET_ENV);
        let old_unit = std::env::var_os(HELPER_UNIT_ENV);
        std::env::set_var(HELPER_SOCKET_ENV, &socket);
        std::env::set_var(HELPER_UNIT_ENV, &unit);

        let fresh = status();
        assert_eq!(fresh.state, HelperState::NotInstalled);
        assert!(!fresh.can_use());

        std::fs::write(&unit, "[Unit]\n").unwrap();
        let installed = status();
        assert_eq!(installed.state, HelperState::InstalledNotRunning);
        assert!(installed.installed);
        assert!(!installed.can_use());

        match old_socket {
            Some(v) => std::env::set_var(HELPER_SOCKET_ENV, v),
            None => std::env::remove_var(HELPER_SOCKET_ENV),
        }
        match old_unit {
            Some(v) => std::env::set_var(HELPER_UNIT_ENV, v),
            None => std::env::remove_var(HELPER_UNIT_ENV),
        }
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[test]
    fn address_supported_accepts_runtime_sockets_and_rejects_other_paths() {
        let uid = current_uid();
        // Default and pid-suffixed sockets in the user's runtime directory.
        assert!(address_supported(Path::new(&format!(
            "/run/user/{uid}/flclash-rs-core.sock"
        ))));
        assert!(address_supported(Path::new(&format!(
            "/run/user/{uid}/flclash-rs-core-1234.sock"
        ))));
        // The data-dir fallback (`<data_dir>/core.sock`), another user's
        // runtime dir and unrelated socket names are not helper-servable.
        assert!(!address_supported(Path::new("/tmp/flclash/core.sock")));
        assert!(!address_supported(Path::new(&format!(
            "/run/user/{}/flclash-rs-core.sock",
            uid.wrapping_add(1)
        ))));
        assert!(!address_supported(Path::new(&format!(
            "/run/user/{uid}/other.sock"
        ))));
    }

    #[test]
    fn install_runs_override_elevation_command_and_surfaces_errors() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("elevate.log");
        let elevate = write_script(
            dir.path(),
            "fake-elevate.sh",
            "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"$ELEVATE_LOG\"\nexit 0\n",
        );
        let helper = dir.path().join("flclash-rs-helper");
        std::fs::write(&helper, b"#!/bin/sh\nexit 0\n").unwrap();
        let old_elevate = std::env::var_os(HELPER_ELEVATE_ENV);
        std::env::set_var(HELPER_ELEVATE_ENV, &elevate);
        std::env::set_var("ELEVATE_LOG", &log);

        install(&helper).unwrap();
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("flclash-rs-helper"), "{logged}");
        assert!(logged.contains("install"), "{logged}");

        let failing = write_script(
            dir.path(),
            "fake-elevate-fail.sh",
            "#!/bin/sh\necho 'not authorized' >&2\nexit 1\n",
        );
        std::env::set_var(HELPER_ELEVATE_ENV, &failing);
        let err = uninstall(&helper).unwrap_err();
        assert!(err.contains("not authorized"), "{err}");
        assert!(err.contains("sudo"), "{err}");
        assert!(err.contains("uninstall"), "{err}");

        std::env::remove_var("ELEVATE_LOG");
        match old_elevate {
            Some(v) => std::env::set_var(HELPER_ELEVATE_ENV, v),
            None => std::env::remove_var(HELPER_ELEVATE_ENV),
        }
    }

    #[test]
    fn install_rejects_missing_helper_binary() {
        let err = install(Path::new("/nonexistent/flclash-rs-helper")).unwrap_err();
        assert!(err.contains("未找到特权服务程序"), "{err}");
    }

    #[test]
    fn helper_client_error_display_is_readable() {
        let err = HelperClientError::Rejected {
            code: "core_mismatch".into(),
            message: "pinned core differs".into(),
        };
        let text = err.to_string();
        assert!(text.contains("core_mismatch"), "{text}");
        assert!(text.contains("pinned core differs"), "{text}");
    }
}
