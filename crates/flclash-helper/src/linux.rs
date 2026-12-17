//! Linux integration for the helper: systemd unit rendering/installation,
//! CLI command helpers and the daemon entry point.
//!
//! `install`/`uninstall` are meant to be run through `pkexec`/`sudo`; the actual
//! work is done by [`install_with`]/[`uninstall_with`] so it can be exercised
//! with a temporary unit directory and a fake systemctl runner in tests.

use std::fs::{OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use crate::core::{sha256_file, CoreInfo, CoreManager};
use crate::hub::Hub;
use crate::protocol::{
    CORE_BIN_NAME, CORE_SHA256_ENV, HELPER_BIN_NAME, HELPER_SOCKET_PATH, HELPER_UNIT_NAME,
    OWNER_GID_ENV, OWNER_UID_ENV,
};

/// Default directory holding the systemd unit.
pub const DEFAULT_UNIT_DIR: &str = "/etc/systemd/system";
/// Core location in the packaged (deb) layout.
pub const DEFAULT_CORE_PATH: &str = "/usr/lib/flclash-rs/concord";
/// Default unit file path (used in messages and by packaging).
pub const DEFAULT_UNIT_PATH: &str = "/etc/systemd/system/flclash-rs-helper.service";
/// Environment variable that overrides the default socket path for `run`.
const SOCKET_ENV: &str = "FLCLASH_RS_HELPER_SOCKET";

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// Output of one external command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs external commands; injectable so install/uninstall can be tested.
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[&str]) -> CommandOutput;
}

/// Runs commands through the real process environment.
#[derive(Debug, Default)]
pub struct RealRunner;

impl CommandRunner for RealRunner {
    fn run(&self, program: &str, args: &[&str]) -> CommandOutput {
        match Command::new(program).args(args).output() {
            Ok(output) => CommandOutput {
                success: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            },
            Err(error) => CommandOutput {
                success: false,
                stdout: String::new(),
                stderr: error.to_string(),
            },
        }
    }
}

/// Options for `install`.
#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub helper_bin: PathBuf,
    pub owner_uid: Option<u32>,
    pub owner_gid: Option<u32>,
    pub unit_dir: Option<PathBuf>,
    pub no_systemctl: bool,
}

/// Options for `uninstall`.
#[derive(Debug, Clone, Default)]
pub struct UninstallOptions {
    pub unit_dir: Option<PathBuf>,
    pub no_systemctl: bool,
}

/// Result of a successful `install`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    pub unit_path: PathBuf,
    pub helper_bin: PathBuf,
    pub owner_uid: u32,
    pub owner_gid: u32,
    pub systemd_actions: Vec<String>,
}

impl InstallReport {
    /// Human-readable confirmation line (printed by the CLI).
    pub fn message(&self) -> String {
        format!(
            "installed {} for user {}:{}",
            self.unit_path.display(),
            self.owner_uid,
            self.owner_gid
        )
    }
}

/// Result of a successful `uninstall`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallReport {
    pub unit_path: PathBuf,
    pub unit_removed: bool,
    pub systemd_actions: Vec<String>,
    pub warnings: Vec<String>,
}

impl UninstallReport {
    /// Human-readable confirmation line (printed by the CLI).
    pub fn message(&self) -> String {
        if self.unit_removed {
            format!("uninstalled {}", self.unit_path.display())
        } else {
            format!(
                "uninstalled {} (no unit was installed)",
                self.unit_path.display()
            )
        }
    }
}

/// Everything `run` needs after CLI/environment resolution.
#[derive(Debug, Clone)]
pub struct RunSpec {
    pub helper_bin: PathBuf,
    pub socket_path: PathBuf,
    pub owner_uid: u32,
    pub owner_gid: u32,
    pub core_bin: Option<PathBuf>,
    pub expected_sha: Option<String>,
}

/// Quotes one `ExecStart` argument for a systemd unit file.
///
/// Plain paths are left unquoted; anything with whitespace or shell/systemd
/// special characters is wrapped in double quotes with `\`, `"`, `$` and `%`
/// escaped (`%` is a systemd specifier introducer, `$` starts variable
/// expansion).
pub fn quote_exec_arg(value: &str) -> String {
    let plain = !value.is_empty()
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ':' | '@' | '=')
        });
    if plain {
        return value.to_string();
    }
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for c in value.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '%' => escaped.push_str("%%"),
            '$' => escaped.push_str("$$"),
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

/// Renders the systemd unit for the helper binary with the given owner.
pub fn render_unit(helper_exe: &Path, owner_uid: u32, owner_gid: u32) -> String {
    format!(
        "[Unit]\n\
         Description=FlClash RS privileged helper\n\
         After=nftables.service iptables.service\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={} run\n\
         Environment={OWNER_UID_ENV}={owner_uid}\n\
         Environment={OWNER_GID_ENV}={owner_gid}\n\
         RuntimeDirectory=flclash-rs\n\
         RuntimeDirectoryMode=0755\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        quote_exec_arg(&helper_exe.to_string_lossy())
    )
}

/// Extracts `FLCLASH_HELPER_OWNER_UID` from an existing unit file, if present.
pub fn existing_unit_owner(unit_contents: &str) -> Option<u32> {
    const KEY: &str = "FLCLASH_HELPER_OWNER_UID=";
    for line in unit_contents.lines() {
        let line = line.trim();
        if !line.starts_with("Environment=") {
            continue;
        }
        let Some((_, rest)) = line.split_once(KEY) else {
            continue;
        };
        let rest = rest.trim().trim_start_matches('"');
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            return digits.parse::<u32>().ok();
        }
    }
    None
}

/// Validates that the helper binary is safe to install from: it and its parent
/// directory must be owned by root and must not be group/world writable.
/// Returns the canonicalized binary path.
pub fn validate_install_safety(helper_exe: &Path) -> Result<PathBuf, String> {
    let exe = std::fs::canonicalize(helper_exe)
        .map_err(|error| format!("helper binary not found: {}: {error}", helper_exe.display()))?;
    let metadata = std::fs::metadata(&exe)
        .map_err(|error| format!("cannot inspect helper binary {}: {error}", exe.display()))?;
    if !metadata.is_file() {
        return Err(format!("helper path is not a file: {}", exe.display()));
    }
    let parent = exe
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| format!("helper binary has no parent directory: {}", exe.display()))?;
    let parent_metadata = std::fs::metadata(parent)
        .map_err(|error| format!("cannot inspect helper directory {}: {error}", parent.display()))?;
    let exe_uid = metadata.uid();
    let parent_uid = parent_metadata.uid();
    let exe_mode = metadata.mode() & 0o777;
    let parent_mode = parent_metadata.mode() & 0o777;
    let safe = exe_uid == 0
        && parent_uid == 0
        && exe_mode & 0o022 == 0
        && parent_mode & 0o022 == 0;
    if !safe {
        return Err(format!(
            "refusing to install from a user-writable or non-root-owned location: {} (owner uid {exe_uid}, mode {exe_mode:o}), directory {} (owner uid {parent_uid}, mode {parent_mode:o}); install the packaged build (deb) instead of running from a user-writable build directory",
            exe.display(),
            parent.display()
        ));
    }
    Ok(exe)
}

/// Resolves the owner UID/GID for `install` from CLI values and the
/// `pkexec`/`sudo` environment. The owner must not be root.
pub fn owner_from_sources(
    cli_uid: Option<u32>,
    cli_gid: Option<u32>,
    pkexec_uid: Option<&str>,
    sudo_uid: Option<&str>,
    sudo_gid: Option<&str>,
    pkexec_gid: Option<&str>,
    lookup_gid: &dyn Fn(u32) -> Option<u32>,
) -> Result<(u32, u32), String> {
    let uid = if let Some(uid) = cli_uid {
        uid
    } else if let Some(value) = non_empty(pkexec_uid) {
        value
            .parse::<u32>()
            .map_err(|_| format!("invalid owner uid from PKEXEC_UID: '{value}'"))?
    } else if let Some(value) = non_empty(sudo_uid) {
        value
            .parse::<u32>()
            .map_err(|_| format!("invalid owner uid from SUDO_UID: '{value}'"))?
    } else {
        return Err(
            "cannot determine the invoking user: run through pkexec/sudo, or pass --owner-uid"
                .to_string(),
        );
    };
    if uid == 0 {
        return Err(
            "refusing to install the helper for user 0 (root): run through pkexec/sudo as a normal user or pass --owner-uid"
                .to_string(),
        );
    }

    let gid = if let Some(gid) = cli_gid {
        gid
    } else if let Some(value) = non_empty(sudo_gid) {
        value
            .parse::<u32>()
            .map_err(|_| format!("invalid owner gid from SUDO_GID: '{value}'"))?
    } else if let Some(value) = non_empty(pkexec_gid) {
        value
            .parse::<u32>()
            .map_err(|_| format!("invalid owner gid from PKEXEC_GID: '{value}'"))?
    } else if let Some(gid) = lookup_gid(uid) {
        gid
    } else {
        return Err(format!(
            "cannot determine the owner gid for uid {uid}: pass --owner-gid or set SUDO_GID"
        ));
    };
    Ok((uid, gid))
}

/// Resolves the owner UID/GID for `run`: CLI overrides environment; a non-root
/// run defaults to the current user.
#[allow(clippy::too_many_arguments)]
pub fn resolve_run_owner(
    cli_uid: Option<u32>,
    cli_gid: Option<u32>,
    euid: u32,
    ruid: u32,
    rgid: u32,
    env_uid: Option<&str>,
    env_gid: Option<&str>,
    lookup_gid: &dyn Fn(u32) -> Option<u32>,
) -> Result<(u32, u32), String> {
    let uid = if let Some(uid) = cli_uid {
        uid
    } else if let Some(value) = non_empty(env_uid) {
        value
            .parse::<u32>()
            .map_err(|_| format!("invalid {OWNER_UID_ENV}: '{value}'"))?
    } else if euid != 0 {
        ruid
    } else {
        return Err(format!(
            "owner uid is required when running as root: pass --owner-uid or set {OWNER_UID_ENV}"
        ));
    };

    let gid = if let Some(gid) = cli_gid {
        gid
    } else if let Some(value) = non_empty(env_gid) {
        value
            .parse::<u32>()
            .map_err(|_| format!("invalid {OWNER_GID_ENV}: '{value}'"))?
    } else if uid == ruid {
        rgid
    } else if let Some(gid) = lookup_gid(uid) {
        gid
    } else {
        return Err(format!(
            "owner gid is required for uid {uid}: pass --owner-gid or set {OWNER_GID_ENV}"
        ));
    };
    Ok((uid, gid))
}

/// Resolves the primary GID of `uid` through `id -g` using `runner`.
pub fn resolve_gid_via(runner: &dyn CommandRunner, uid: u32) -> Option<u32> {
    let output = runner.run("id", &["-g", &uid.to_string()]);
    if !output.success {
        return None;
    }
    output.stdout.trim().parse::<u32>().ok()
}

/// Resolves the primary GID of `uid` through the real `id -g`.
pub fn resolve_gid_for_uid(uid: u32) -> Option<u32> {
    resolve_gid_via(&RealRunner, uid)
}

/// Reads the owner uid/gid captured by `pkexec`/`sudo` from the environment.
pub fn invoking_owner(cli_uid: Option<u32>, cli_gid: Option<u32>) -> Result<(u32, u32), String> {
    let env_value = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let pkexec_uid = env_value("PKEXEC_UID");
    let sudo_uid = env_value("SUDO_UID");
    let sudo_gid = env_value("SUDO_GID");
    let pkexec_gid = env_value("PKEXEC_GID");
    let lookup = |uid: u32| resolve_gid_for_uid(uid);
    owner_from_sources(
        cli_uid,
        cli_gid,
        pkexec_uid.as_deref(),
        sudo_uid.as_deref(),
        sudo_gid.as_deref(),
        pkexec_gid.as_deref(),
        &lookup,
    )
}

fn failure_detail(output: &CommandOutput) -> String {
    let stderr = output.stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_string();
    }
    let stdout = output.stdout.trim();
    if !stdout.is_empty() {
        return stdout.to_string();
    }
    "command exited with an error".to_string()
}

fn systemctl_call(runner: &dyn CommandRunner, args: &[&str]) -> Result<String, String> {
    let output = runner.run("systemctl", args);
    let display = format!("systemctl {}", args.join(" "));
    if output.success {
        Ok(display)
    } else {
        Err(format!("{display} failed: {}", failure_detail(&output)))
    }
}

fn try_systemctl(
    runner: &dyn CommandRunner,
    args: &[&str],
    actions: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    match systemctl_call(runner, args) {
        Ok(display) => actions.push(display),
        Err(error) => warnings.push(error),
    }
}

/// Writes the unit file atomically with mode 0644 and returns its path.
pub fn write_unit_file(unit_dir: &Path, unit_contents: &str) -> Result<PathBuf, String> {
    if !unit_dir.exists() {
        std::fs::create_dir_all(unit_dir).map_err(|error| {
            format!(
                "cannot create unit directory {}: {error}",
                unit_dir.display()
            )
        })?;
        let _ = std::fs::set_permissions(unit_dir, Permissions::from_mode(0o755));
    }
    let unit_path = unit_dir.join(HELPER_UNIT_NAME);
    let temp_path = unit_dir.join(format!(
        ".{HELPER_UNIT_NAME}.tmp-{}",
        std::process::id()
    ));
    let write_result = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp_path)
            .map_err(|error| format!("cannot create {}: {error}", temp_path.display()))?;
        file.write_all(unit_contents.as_bytes())
            .map_err(|error| format!("cannot write {}: {error}", temp_path.display()))?;
        file.sync_all()
            .map_err(|error| format!("cannot sync {}: {error}", temp_path.display()))?;
        std::fs::set_permissions(&temp_path, Permissions::from_mode(0o644))
            .map_err(|error| format!("cannot chmod {}: {error}", temp_path.display()))?;
        std::fs::rename(&temp_path, &unit_path)
            .map_err(|error| format!("cannot install {}: {error}", unit_path.display()))?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(unit_path)
}

fn install_with(
    options: &InstallOptions,
    runner: &dyn CommandRunner,
    skip_checks: bool,
) -> Result<InstallReport, String> {
    if !skip_checks && unsafe { libc::geteuid() } != 0 {
        return Err("install requires root; run through pkexec/sudo".to_string());
    }
    let helper_bin = if skip_checks {
        std::fs::canonicalize(&options.helper_bin).map_err(|error| {
            format!(
                "helper binary not found: {}: {error}",
                options.helper_bin.display()
            )
        })?
    } else {
        validate_install_safety(&options.helper_bin)?
    };
    let (owner_uid, owner_gid) = invoking_owner(options.owner_uid, options.owner_gid)?;
    let unit_dir = options
        .unit_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_UNIT_DIR));
    let unit_path = unit_dir.join(HELPER_UNIT_NAME);
    if let Ok(existing) = std::fs::read_to_string(&unit_path) {
        if let Some(existing_uid) = existing_unit_owner(&existing) {
            if existing_uid != owner_uid {
                return Err(format!(
                    "{} is already installed for user {existing_uid}; another user owns this helper: uninstall it first or install for user {existing_uid}",
                    unit_path.display()
                ));
            }
        }
    }
    let unit = render_unit(&helper_bin, owner_uid, owner_gid);
    let unit_path = write_unit_file(&unit_dir, &unit)?;
    let mut systemd_actions = Vec::new();
    if !options.no_systemctl {
        systemd_actions.push(systemctl_call(runner, &["daemon-reload"])?);
        systemd_actions.push(systemctl_call(runner, &["enable", HELPER_UNIT_NAME])?);
        systemd_actions.push(systemctl_call(runner, &["restart", HELPER_UNIT_NAME])?);
    }
    Ok(InstallReport {
        unit_path,
        helper_bin,
        owner_uid,
        owner_gid,
        systemd_actions,
    })
}

/// Installs the helper systemd unit for the invoking user.
///
/// Requires root. The helper binary and its parent directory must be
/// root-owned and not group/world writable; the running binary is used as
/// `ExecStart`. An existing unit owned by another user is never replaced.
pub fn install(options: &InstallOptions) -> Result<InstallReport, String> {
    install_with(options, &RealRunner, false)
}

fn uninstall_with(
    options: &UninstallOptions,
    runner: &dyn CommandRunner,
    skip_root_check: bool,
) -> Result<UninstallReport, String> {
    if !skip_root_check && unsafe { libc::geteuid() } != 0 {
        return Err(
            "uninstall requires root; run through pkexec/sudo (or pass --unit-dir for a test install)"
                .to_string(),
        );
    }
    let unit_dir = options
        .unit_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_UNIT_DIR));
    let unit_path = unit_dir.join(HELPER_UNIT_NAME);
    let mut systemd_actions = Vec::new();
    let mut warnings = Vec::new();
    if !options.no_systemctl {
        try_systemctl(
            runner,
            &["disable", "--now", HELPER_UNIT_NAME],
            &mut systemd_actions,
            &mut warnings,
        );
    }
    let unit_removed = match std::fs::remove_file(&unit_path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("cannot remove {}: {error}", unit_path.display())),
    };
    if !options.no_systemctl {
        try_systemctl(
            runner,
            &["daemon-reload"],
            &mut systemd_actions,
            &mut warnings,
        );
    }
    Ok(UninstallReport {
        unit_path,
        unit_removed,
        systemd_actions,
        warnings,
    })
}

/// Disables/stops the helper unit, removes the unit file and runs
/// `systemctl daemon-reload`. Idempotent when the unit is absent.
///
/// Requires root unless `--unit-dir` is passed (test mode).
pub fn uninstall(options: &UninstallOptions) -> Result<UninstallReport, String> {
    uninstall_with(options, &RealRunner, options.unit_dir.is_some())
}

/// Resolves the core binary: explicit `--core`, then `concord` next to the
/// helper, then the packaged `/usr/lib/flclash-rs/concord`.
pub fn resolve_core_bin(explicit: Option<&Path>, helper_bin: &Path) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(parent) = helper_bin.parent() {
        if !parent.as_os_str().is_empty() {
            candidates.push(parent.join(CORE_BIN_NAME));
        }
    }
    candidates.push(PathBuf::from(DEFAULT_CORE_PATH));
    candidates.into_iter().find(|candidate| candidate.is_file())
}

/// Validates that `value` is 64 lowercase hex characters.
pub fn validate_sha256_hex(value: &str) -> Result<(), String> {
    let valid = value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if valid {
        Ok(())
    } else {
        Err(format!(
            "expected core SHA-256 must be 64 lowercase hex characters, got '{value}'"
        ))
    }
}

/// Resolves the expected core SHA-256: `--expected-sha`, then the runtime
/// environment, then the build-time pin. Returns lowercase hex.
pub fn resolve_expected_sha(cli: Option<&str>) -> Option<String> {
    let normalize = |value: &str| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_ascii_lowercase())
        }
    };
    if let Some(value) = cli.and_then(normalize) {
        return Some(value);
    }
    if let Some(value) = std::env::var(CORE_SHA256_ENV).ok().as_deref().and_then(normalize) {
        return Some(value);
    }
    option_env!("FLCLASH_RS_CORE_SHA256")
        .and_then(normalize)
}

/// Runs the helper daemon. Returns the process exit code.
pub fn run(spec: RunSpec) -> i32 {
    let euid = unsafe { libc::geteuid() };

    let Some(core_hint) = resolve_core_bin(spec.core_bin.as_deref(), &spec.helper_bin) else {
        eprintln!(
            "[flclash-rs-helper] error: core binary not found (looked next to {} and at {DEFAULT_CORE_PATH}); pass --core <path>",
            spec.helper_bin.display()
        );
        return 2;
    };
    let core_path = match std::fs::canonicalize(&core_hint) {
        Ok(path) => path,
        Err(error) => {
            eprintln!(
                "[flclash-rs-helper] error: core binary not found: {}: {error}",
                core_hint.display()
            );
            return 2;
        }
    };
    if !core_path.is_file() {
        eprintln!(
            "[flclash-rs-helper] error: core binary is not a file: {}",
            core_path.display()
        );
        return 2;
    }
    let actual_sha = match sha256_file(&core_path) {
        Ok(sha) => sha,
        Err(error) => {
            eprintln!(
                "[flclash-rs-helper] error: cannot hash core binary {}: {error}",
                core_path.display()
            );
            return 2;
        }
    };
    let expected = resolve_expected_sha(spec.expected_sha.as_deref());
    let pinned = match expected {
        Some(expected) => {
            if let Err(message) = validate_sha256_hex(&expected) {
                eprintln!("[flclash-rs-helper] error: {message}");
                return 2;
            }
            if expected != actual_sha {
                eprintln!(
                    "[flclash-rs-helper] error: core SHA-256 mismatch: expected {expected}, got {actual_sha} for {}; refusing to start",
                    core_path.display()
                );
                return 2;
            }
            true
        }
        None => {
            eprintln!(
                "[flclash-rs-helper] warning: no pinned core SHA-256; trusting {} (sha256 {actual_sha}); pass --expected-sha HEX or set {CORE_SHA256_ENV}",
                core_path.display()
            );
            false
        }
    };

    if euid == 0 {
        if spec.owner_uid == 0 {
            eprintln!("[flclash-rs-helper] warning: owner uid is 0; cores will run as root");
        }
    } else {
        eprintln!(
            "[flclash-rs-helper] warning: running without root (euid={euid}); TUN is unavailable and cores spawn as the current user"
        );
    }

    let manager = Arc::new(CoreManager::new(CoreInfo {
        path: core_path,
        sha256: actual_sha,
        owner_uid: spec.owner_uid,
        owner_gid: spec.owner_gid,
        euid,
        pinned,
    }));
    Hub::new(manager, spec.socket_path).run()
}

/// Reads the socket path default for `run`: `$FLCLASH_RS_HELPER_SOCKET` or the
/// protocol default.
pub fn default_socket_path() -> PathBuf {
    std::env::var(SOCKET_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(HELPER_SOCKET_PATH))
}

/// Name of the installed helper binary (for messages/tests).
pub fn helper_bin_name() -> &'static str {
    HELPER_BIN_NAME
}

/// Default unit path (for messages/tests).
pub fn default_unit_path() -> PathBuf {
    PathBuf::from(DEFAULT_UNIT_PATH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::TempDir;

    #[derive(Default)]
    struct FakeRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        fail_on: Mutex<Option<String>>,
        id_output: Mutex<Option<String>>,
    }

    impl FakeRunner {
        fn with_failure(fail_on: &str) -> Self {
            let runner = Self::default();
            *runner.fail_on.lock().expect("fail_on") = Some(fail_on.to_string());
            runner
        }

        fn calls(&self) -> Vec<String> {
            self.calls
                .lock()
                .expect("calls")
                .iter()
                .map(|(program, args)| format!("{program} {}", args.join(" ")).trim().to_string())
                .collect()
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[&str]) -> CommandOutput {
            let command = format!("{program} {}", args.join(" ")).trim().to_string();
            self.calls.lock().expect("calls").push((
                program.to_string(),
                args.iter().map(|arg| arg.to_string()).collect(),
            ));
            let should_fail = self
                .fail_on
                .lock()
                .expect("fail_on")
                .as_deref()
                .map(|needle| command.contains(needle))
                .unwrap_or(false);
            if should_fail {
                return CommandOutput {
                    success: false,
                    stdout: String::new(),
                    stderr: format!("simulated failure for: {command}"),
                };
            }
            if program == "id" {
                let output = self
                    .id_output
                    .lock()
                    .expect("id_output")
                    .clone()
                    .unwrap_or_else(|| "1000\n".to_string());
                return CommandOutput {
                    success: true,
                    stdout: output,
                    stderr: String::new(),
                };
            }
            CommandOutput {
                success: true,
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    }

    fn stub_helper(dir: &Path) -> PathBuf {
        let path = dir.join("flclash-rs-helper");
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write stub");
        std::fs::set_permissions(&path, Permissions::from_mode(0o755)).expect("chmod stub");
        std::fs::canonicalize(path).expect("canonicalize stub")
    }

    fn no_gid_lookup(_uid: u32) -> Option<u32> {
        None
    }

    #[test]
    fn exec_arg_quoting_is_safe_for_systemd() {
        assert_eq!(
            quote_exec_arg("/usr/lib/flclash-rs/flclash-rs-helper"),
            "/usr/lib/flclash-rs/flclash-rs-helper"
        );
        assert_eq!(
            quote_exec_arg("/opt/my app/flclash helper"),
            "\"/opt/my app/flclash helper\""
        );
        assert_eq!(
            quote_exec_arg("/tmp/weird\"name"),
            "\"/tmp/weird\\\"name\""
        );
        assert_eq!(quote_exec_arg("/tmp/back\\slash"), "\"/tmp/back\\\\slash\"");
        assert_eq!(quote_exec_arg("/tmp/100%"), "\"/tmp/100%%\"");
        assert_eq!(quote_exec_arg("/tmp/$HOME"), "\"/tmp/$$HOME\"");
        assert_eq!(quote_exec_arg(""), "\"\"");
        assert_eq!(quote_exec_arg("/tmp/a=b"), "/tmp/a=b");
    }

    #[test]
    fn unit_rendering_contains_required_directives() {
        let unit = render_unit(Path::new("/usr/lib/flclash-rs/flclash-rs-helper"), 1000, 1001);
        for expected in [
            "[Unit]",
            "Description=FlClash RS privileged helper",
            "After=nftables.service iptables.service",
            "[Service]",
            "Type=simple",
            "ExecStart=/usr/lib/flclash-rs/flclash-rs-helper run",
            "Environment=FLCLASH_HELPER_OWNER_UID=1000",
            "Environment=FLCLASH_HELPER_OWNER_GID=1001",
            "RuntimeDirectory=flclash-rs",
            "RuntimeDirectoryMode=0755",
            "Restart=on-failure",
            "RestartSec=5",
            "[Install]",
            "WantedBy=multi-user.target",
        ] {
            assert!(unit.lines().any(|line| line == expected), "missing line: {expected}\nunit:\n{unit}");
        }
        assert!(unit.ends_with('\n'));
        assert_eq!(
            unit.lines().filter(|line| line.starts_with("ExecStart=")).count(),
            1
        );

        // Paths with spaces are quoted.
        let quoted = render_unit(Path::new("/opt/my app/flclash helper"), 42, 43);
        assert!(
            quoted.contains("ExecStart=\"/opt/my app/flclash helper\" run"),
            "{quoted}"
        );
        assert!(quoted.contains("Environment=FLCLASH_HELPER_OWNER_UID=42"));
        assert!(quoted.contains("Environment=FLCLASH_HELPER_OWNER_GID=43"));
    }

    #[test]
    fn existing_unit_owner_parses_owner_uid() {
        let unit = render_unit(Path::new("/usr/lib/flclash-rs/flclash-rs-helper"), 1000, 1000);
        assert_eq!(existing_unit_owner(&unit), Some(1000));

        let quoted = "[Service]\nEnvironment=\"FLCLASH_HELPER_OWNER_UID=1234\"\n";
        assert_eq!(existing_unit_owner(quoted), Some(1234));

        let combined = "Environment=FLCLASH_HELPER_OWNER_GID=10 FLCLASH_HELPER_OWNER_UID=5678\n";
        assert_eq!(existing_unit_owner(combined), Some(5678));

        assert_eq!(existing_unit_owner("[Service]\nType=simple\n"), None);
        assert_eq!(
            existing_unit_owner("Environment=FLCLASH_HELPER_OWNER_UID=notanumber\n"),
            None
        );
        // Only `Environment=` lines are considered.
        assert_eq!(
            existing_unit_owner("# FLCLASH_HELPER_OWNER_UID=42\n"),
            None
        );
    }

    #[test]
    fn install_owner_resolution_prefers_cli_then_pkexec_then_sudo() {
        let lookup = |uid: u32| (uid == 1000).then_some(1000);

        // CLI wins over everything.
        assert_eq!(
            owner_from_sources(Some(1001), Some(1002), Some("1000"), Some("1000"), Some("1000"), None, &lookup),
            Ok((1001, 1002))
        );
        // pkexec: uid from PKEXEC_UID, gid falls back to `id -g`.
        assert_eq!(
            owner_from_sources(None, None, Some("1000"), Some("1001"), None, None, &lookup),
            Ok((1000, 1000))
        );
        // sudo: uid from SUDO_UID, gid from SUDO_GID.
        assert_eq!(
            owner_from_sources(None, None, None, Some("1000"), Some("100"), None, &lookup),
            Ok((1000, 100))
        );
        // No source: clear error.
        let error = owner_from_sources(None, None, None, None, None, None, &lookup).expect_err("no owner");
        assert!(error.contains("--owner-uid"), "{error}");
        // Invalid and root uids are rejected.
        let error = owner_from_sources(None, None, Some("abc"), None, None, None, &lookup).expect_err("bad uid");
        assert!(error.contains("PKEXEC_UID"), "{error}");
        let error = owner_from_sources(None, None, Some("0"), None, None, None, &lookup).expect_err("root uid");
        assert!(error.contains("user 0"), "{error}");
        // Unresolvable gid is an error.
        let error = owner_from_sources(None, None, Some("1000"), None, None, None, &no_gid_lookup).expect_err("no gid");
        assert!(error.contains("owner gid"), "{error}");
    }

    #[test]
    fn run_owner_resolution_defaults_and_requires_uid_for_root() {
        let lookup = |uid: u32| (uid == 1000).then_some(1000);

        // Non-root run without flags defaults to the current user.
        assert_eq!(
            resolve_run_owner(None, None, 1000, 1000, 1000, None, None, &lookup),
            Ok((1000, 1000))
        );
        // CLI overrides env.
        assert_eq!(
            resolve_run_owner(Some(1001), Some(1002), 1000, 1000, 1000, Some("1000"), Some("1000"), &lookup),
            Ok((1001, 1002))
        );
        // Env is used when CLI is absent; gid resolved through `id -g` for other uids.
        assert_eq!(
            resolve_run_owner(None, None, 1000, 1000, 1000, Some("1000"), None, &lookup),
            Ok((1000, 1000))
        );
        assert_eq!(
            resolve_run_owner(None, None, 1000, 1000, 1000, Some("2000"), None, &lookup),
            Err("owner gid is required for uid 2000: pass --owner-gid or set FLCLASH_HELPER_OWNER_GID".to_string())
        );
        let lookup_2000 = |uid: u32| (uid == 2000).then_some(2000);
        assert_eq!(
            resolve_run_owner(None, None, 1000, 1000, 1000, Some("2000"), None, &lookup_2000),
            Ok((2000, 2000))
        );
        // Root run requires an explicit or environment owner uid.
        let error = resolve_run_owner(None, None, 0, 0, 0, None, None, &lookup).expect_err("root needs owner");
        assert!(error.contains("--owner-uid"), "{error}");
        assert_eq!(
            resolve_run_owner(Some(1000), Some(1000), 0, 0, 0, None, None, &lookup),
            Ok((1000, 1000))
        );
        let error = resolve_run_owner(None, None, 1000, 1000, 1000, Some("bogus"), None, &lookup).expect_err("bad env");
        assert!(error.contains("FLCLASH_HELPER_OWNER_UID"), "{error}");
    }

    #[test]
    fn gid_lookup_parses_id_g_output() {
        let runner = FakeRunner::default();
        *runner.id_output.lock().expect("id_output") = Some("1000\n".to_string());
        assert_eq!(resolve_gid_via(&runner, 1000), Some(1000));
        assert_eq!(
            runner.calls(),
            vec!["id -g 1000".to_string()],
            "unexpected id invocation"
        );

        let failing = FakeRunner::with_failure("id -g");
        assert_eq!(resolve_gid_via(&failing, 1000), None);
        let junk = FakeRunner::default();
        *junk.id_output.lock().expect("id_output") = Some("not-a-gid\n".to_string());
        assert_eq!(resolve_gid_via(&junk, 1000), None);
    }

    #[test]
    fn install_safety_rejects_user_writable_binaries_and_accepts_root_owned() {
        let dir = TempDir::new().expect("tempdir");
        let stub = stub_helper(dir.path());
        let error = validate_install_safety(&stub).expect_err("non-root exe must be refused");
        assert!(error.contains("root-owned"), "{error}");
        assert!(error.contains("build directory"), "{error}");

        let missing = dir.path().join("missing-helper");
        let error = validate_install_safety(&missing).expect_err("missing exe must be refused");
        assert!(error.contains("not found"), "{error}");

        // A system binary is root-owned in a root-owned, non-writable directory.
        let safe = validate_install_safety(Path::new("/bin/sh")).expect("/bin/sh must be accepted");
        assert!(safe.is_absolute());
    }

    #[test]
    fn install_writes_unit_runs_systemctl_and_refuses_another_owner() {
        let dir = TempDir::new().expect("tempdir");
        let helper = stub_helper(dir.path());
        let unit_dir = dir.path().join("systemd");
        let runner = FakeRunner::default();
        let options = InstallOptions {
            helper_bin: helper.clone(),
            owner_uid: Some(1000),
            owner_gid: Some(1000),
            unit_dir: Some(unit_dir.clone()),
            no_systemctl: false,
        };

        let report = install_with(&options, &runner, true).expect("install");
        assert_eq!(report.unit_path, unit_dir.join(HELPER_UNIT_NAME));
        assert_eq!(report.helper_bin, helper);
        assert_eq!((report.owner_uid, report.owner_gid), (1000, 1000));
        assert_eq!(
            report.systemd_actions,
            vec![
                "systemctl daemon-reload".to_string(),
                format!("systemctl enable {HELPER_UNIT_NAME}"),
                format!("systemctl restart {HELPER_UNIT_NAME}"),
            ]
        );
        assert_eq!(runner.calls(), report.systemd_actions);

        let contents = std::fs::read_to_string(&report.unit_path).expect("unit file");
        assert!(contents.contains(&format!("ExecStart={} run", helper.display())), "{contents}");
        assert!(contents.contains("Environment=FLCLASH_HELPER_OWNER_UID=1000"));
        assert!(contents.contains("Environment=FLCLASH_HELPER_OWNER_GID=1000"));
        let mode = std::fs::metadata(&report.unit_path).expect("stat unit").permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
        // No temporary files are left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&unit_dir)
            .expect("read unit dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != HELPER_UNIT_NAME)
            .collect();
        assert!(leftovers.is_empty(), "unexpected files: {leftovers:?}");

        // Reinstalling for the same owner is allowed and refreshes the unit.
        let again = install_with(&options, &runner, true).expect("reinstall same owner");
        assert_eq!(again.unit_path, report.unit_path);
        assert_eq!(runner.calls().len(), 6);

        // A different owner is refused before anything is touched.
        let other = InstallOptions {
            owner_uid: Some(2000),
            owner_gid: Some(2000),
            ..options.clone()
        };
        let calls_before = runner.calls().len();
        let error = install_with(&other, &runner, true).expect_err("other owner must be refused");
        assert!(error.contains("already installed for user 1000"), "{error}");
        assert!(error.contains("another user"), "{error}");
        assert_eq!(runner.calls().len(), calls_before);
        let contents_after = std::fs::read_to_string(&report.unit_path).expect("unit still present");
        assert_eq!(contents_after, contents);
    }

    #[test]
    fn install_without_systemctl_skips_commands_and_propagates_failures() {
        let dir = TempDir::new().expect("tempdir");
        let helper = stub_helper(dir.path());
        let unit_dir = dir.path().join("systemd");

        let quiet = FakeRunner::default();
        let options = InstallOptions {
            helper_bin: helper.clone(),
            owner_uid: Some(1000),
            owner_gid: Some(1000),
            unit_dir: Some(unit_dir.clone()),
            no_systemctl: true,
        };
        let report = install_with(&options, &quiet, true).expect("install without systemctl");
        assert!(report.systemd_actions.is_empty());
        assert!(quiet.calls().is_empty());
        assert!(report.unit_path.exists());

        // A failing restart is reported as an install error.
        let failing = FakeRunner::with_failure("systemctl restart");
        let options = InstallOptions {
            no_systemctl: false,
            ..options
        };
        let error = install_with(&options, &failing, true).expect_err("restart failure must fail install");
        assert!(error.contains("systemctl restart"), "{error}");
        assert!(error.contains("simulated failure"), "{error}");
    }

    #[test]
    fn install_and_uninstall_require_root_outside_test_mode() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = TempDir::new().expect("tempdir");
        let helper = stub_helper(dir.path());
        let options = InstallOptions {
            helper_bin: helper,
            owner_uid: Some(1000),
            owner_gid: Some(1000),
            unit_dir: Some(dir.path().join("systemd")),
            no_systemctl: true,
        };
        let error = install(&options).expect_err("non-root install must fail");
        assert!(error.contains("install requires root"), "{error}");
        assert!(error.contains("pkexec/sudo"), "{error}");

        let error = uninstall(&UninstallOptions {
            unit_dir: None,
            no_systemctl: true,
        })
        .expect_err("non-root uninstall must fail");
        assert!(error.contains("uninstall requires root"), "{error}");
    }

    #[test]
    fn uninstall_disables_removes_the_unit_and_is_idempotent() {
        let dir = TempDir::new().expect("tempdir");
        let unit_dir = dir.path().join("systemd");
        let unit = render_unit(Path::new("/usr/lib/flclash-rs/flclash-rs-helper"), 1000, 1000);
        let unit_path = write_unit_file(&unit_dir, &unit).expect("write unit");
        let runner = FakeRunner::default();
        let options = UninstallOptions {
            unit_dir: Some(unit_dir.clone()),
            no_systemctl: false,
        };

        let report = uninstall_with(&options, &runner, true).expect("uninstall");
        assert_eq!(report.unit_path, unit_path);
        assert!(report.unit_removed);
        assert!(!unit_path.exists());
        assert!(report.warnings.is_empty());
        assert_eq!(
            report.systemd_actions,
            vec![
                format!("systemctl disable --now {HELPER_UNIT_NAME}"),
                "systemctl daemon-reload".to_string(),
            ]
        );
        assert_eq!(runner.calls(), report.systemd_actions);

        // Uninstalling again is a no-op success.
        let again = uninstall_with(&options, &runner, true).expect("idempotent uninstall");
        assert!(!again.unit_removed);
        assert!(again.message().contains("no unit was installed"));
    }

    #[test]
    fn uninstall_ignores_systemctl_failures_and_reports_warnings() {
        let dir = TempDir::new().expect("tempdir");
        let unit_dir = dir.path().join("systemd");
        let unit = render_unit(Path::new("/usr/lib/flclash-rs/flclash-rs-helper"), 1000, 1000);
        let unit_path = write_unit_file(&unit_dir, &unit).expect("write unit");

        let runner = FakeRunner::with_failure("systemctl");
        let report = uninstall_with(
            &UninstallOptions {
                unit_dir: Some(unit_dir),
                no_systemctl: false,
            },
            &runner,
            true,
        )
        .expect("uninstall must tolerate systemctl failures");
        assert!(report.unit_removed);
        assert!(!unit_path.exists());
        assert!(report.systemd_actions.is_empty());
        assert_eq!(report.warnings.len(), 2, "{:?}", report.warnings);
        assert!(report.warnings.iter().all(|warning| warning.contains("simulated failure")));
    }

    #[test]
    fn uninstall_with_unit_dir_runs_non_root_and_skips_systemctl() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = TempDir::new().expect("tempdir");
        let unit_dir = dir.path().join("systemd");
        let unit = render_unit(Path::new("/usr/lib/flclash-rs/flclash-rs-helper"), 1000, 1000);
        let unit_path = write_unit_file(&unit_dir, &unit).expect("write unit");
        let report = uninstall(&UninstallOptions {
            unit_dir: Some(unit_dir),
            no_systemctl: true,
        })
        .expect("test-mode uninstall");
        assert!(report.unit_removed);
        assert!(!unit_path.exists());
        assert!(report.systemd_actions.is_empty());
    }

    #[test]
    fn resolve_core_bin_prefers_explicit_then_sibling_then_packaged_path() {
        let dir = TempDir::new().expect("tempdir");
        let helper = dir.path().join("flclash-rs-helper");
        std::fs::write(&helper, "#!/bin/sh\n").expect("write helper");
        let sibling = dir.path().join("concord");
        std::fs::write(&sibling, "#!/bin/sh\n").expect("write sibling core");

        // Explicit always wins, even if the file does not exist.
        let explicit = dir.path().join("elsewhere/concord");
        assert_eq!(
            resolve_core_bin(Some(&explicit), &helper),
            Some(explicit.clone())
        );

        // Sibling `concord` next to the helper is preferred over the packaged path.
        assert_eq!(resolve_core_bin(None, &helper), Some(sibling));

        // Without a sibling the packaged path is used when present.
        std::fs::remove_file(dir.path().join("concord")).expect("remove sibling");
        let resolved = resolve_core_bin(None, &helper);
        let packaged = PathBuf::from(DEFAULT_CORE_PATH);
        assert!(
            resolved.is_none() || resolved == Some(packaged.clone()),
            "unexpected resolution: {resolved:?}"
        );
        if packaged.is_file() {
            assert_eq!(resolved, Some(packaged));
        } else {
            assert_eq!(resolved, None);
        }
    }

    #[test]
    fn sha_validation_and_expected_sha_resolution() {
        let valid = "ab".repeat(32);
        assert!(validate_sha256_hex(&valid).is_ok());
        assert!(validate_sha256_hex(&"AB".repeat(32)).is_err());
        assert!(validate_sha256_hex(&"ab".repeat(31)).is_err());
        assert!(validate_sha256_hex(&"zz".repeat(32)).is_err());
        assert!(validate_sha256_hex("").is_err());

        // CLI value is normalized to lowercase; blank values fall through.
        assert_eq!(
            resolve_expected_sha(Some(&"AB".repeat(32))).as_deref(),
            Some(valid.as_str())
        );
        let without_cli = resolve_expected_sha(Some("   "));
        let env_value = std::env::var(CORE_SHA256_ENV).ok().map(|value| value.trim().to_ascii_lowercase());
        let compile_time = option_env!("FLCLASH_RS_CORE_SHA256")
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        assert_eq!(without_cli, env_value.filter(|value| !value.is_empty()).or(compile_time));
    }

    #[test]
    fn run_rejects_missing_or_mismatched_core_before_binding() {
        let dir = TempDir::new().expect("tempdir");
        let helper = dir.path().join("flclash-rs-helper");
        std::fs::write(&helper, "#!/bin/sh\n").expect("write helper");
        let socket = dir.path().join("helper.sock");

        // Missing explicit core: exit 2, no socket created.
        let code = run(RunSpec {
            helper_bin: helper.clone(),
            socket_path: socket.clone(),
            owner_uid: 1000,
            owner_gid: 1000,
            core_bin: Some(dir.path().join("missing-concord")),
            expected_sha: None,
        });
        assert_eq!(code, 2);
        assert!(!socket.exists());

        // Existing core with a wrong expected SHA: exit 2, no socket created.
        let core = dir.path().join("concord");
        std::fs::write(&core, "#!/bin/sh\nexec sleep 30\n").expect("write core");
        let code = run(RunSpec {
            helper_bin: helper.clone(),
            socket_path: socket.clone(),
            owner_uid: 1000,
            owner_gid: 1000,
            core_bin: Some(core.clone()),
            expected_sha: Some("0".repeat(64)),
        });
        assert_eq!(code, 2);
        assert!(!socket.exists());

        // Malformed expected SHA: exit 2.
        let code = run(RunSpec {
            helper_bin: helper,
            socket_path: socket.clone(),
            owner_uid: 1000,
            owner_gid: 1000,
            core_bin: Some(core),
            expected_sha: Some("not-hex".to_string()),
        });
        assert_eq!(code, 2);
        assert!(!socket.exists());
    }

    #[test]
    fn default_socket_path_uses_env_override_then_protocol_default() {
        let previous = std::env::var(SOCKET_ENV).ok();
        // SAFETY: this test is the only one touching SOCKET_ENV; restored below.
        unsafe { std::env::remove_var(SOCKET_ENV) };
        assert_eq!(default_socket_path(), PathBuf::from(HELPER_SOCKET_PATH));
        unsafe { std::env::set_var(SOCKET_ENV, "/tmp/custom-helper.sock") };
        assert_eq!(default_socket_path(), PathBuf::from("/tmp/custom-helper.sock"));
        unsafe { std::env::set_var(SOCKET_ENV, "   ") };
        assert_eq!(default_socket_path(), PathBuf::from(HELPER_SOCKET_PATH));
        match previous {
            Some(value) => unsafe { std::env::set_var(SOCKET_ENV, value) },
            None => unsafe { std::env::remove_var(SOCKET_ENV) },
        }
    }

    #[test]
    fn helper_and_unit_names_match_protocol_constants() {
        assert_eq!(helper_bin_name(), "flclash-rs-helper");
        assert_eq!(default_unit_path(), PathBuf::from(DEFAULT_UNIT_PATH));
        assert_eq!(DEFAULT_UNIT_PATH, format!("/etc/systemd/system/{HELPER_UNIT_NAME}"));
    }
}
