//! CLI entry point for the FlClash RS privileged helper.
//!
//! `flclash-rs-helper [run|install|uninstall|version|help] [flags]`; with no
//! command (or a leading flag) the `run` daemon is started, which keeps
//! `ExecStart=<helper> run` and bare `flclash-rs-helper` invocations working.

use std::path::PathBuf;
use std::process::ExitCode;

use flclash_helper::linux::{
    self, resolve_gid_for_uid, InstallOptions, RunSpec, UninstallOptions,
};
use flclash_helper::protocol::{OWNER_GID_ENV, OWNER_UID_ENV};

const USAGE: &str = "\
flclash-rs-helper — privileged helper daemon for FlClash RS

USAGE:
    flclash-rs-helper [run] [OPTIONS]
    flclash-rs-helper install [OPTIONS]
    flclash-rs-helper uninstall [OPTIONS]
    flclash-rs-helper version
    flclash-rs-helper help

COMMANDS:
    run        Run the helper daemon (default when no command is given)
    install    Install the systemd unit for the invoking user (root, via pkexec/sudo)
    uninstall  Disable and remove the systemd unit (root, via pkexec/sudo)
    version    Print the helper version
    help       Print this help

RUN OPTIONS:
    --socket <PATH>        Unix socket to listen on (default: $FLCLASH_RS_HELPER_SOCKET,
                           then /run/flclash-rs/helper.sock)
    --owner-uid <UID>      UID allowed to talk to the helper (default: $FLCLASH_HELPER_OWNER_UID,
                           else the current user when not running as root)
    --owner-gid <GID>      GID used for spawned cores (default: $FLCLASH_HELPER_OWNER_GID,
                           else the current user, then `id -g <uid>`)
    --core <PATH>          Concord core binary (default: next to this binary, then
                           /usr/lib/flclash-rs/concord)
    --expected-sha <HEX>   Expected SHA-256 of the core binary (default: $FLCLASH_RS_CORE_SHA256,
                           then the build-time pin)

INSTALL OPTIONS:
    --owner-uid <UID>      Owner UID (default: $PKEXEC_UID, then $SUDO_UID)
    --owner-gid <GID>      Owner GID (default: $SUDO_GID, then `id -g <uid>`)
    --unit-dir <DIR>       systemd unit directory (default: /etc/systemd/system)
    --no-systemctl         Write the unit without calling systemctl

UNINSTALL OPTIONS:
    --unit-dir <DIR>       systemd unit directory (default: /etc/systemd/system)
    --no-systemctl         Skip systemctl calls

ENVIRONMENT:
    FLCLASH_RS_HELPER_SOCKET   Default socket path for `run`
    FLCLASH_HELPER_OWNER_UID   Owner UID for `run`
    FLCLASH_HELPER_OWNER_GID   Owner GID for `run`
    FLCLASH_RS_CORE_SHA256     Expected core SHA-256 for `run`
";

#[derive(Debug)]
enum CliError {
    Usage(String),
    Runtime(String),
}

impl CliError {
    fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    fn runtime(message: impl Into<String>) -> Self {
        Self::Runtime(message.into())
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run_cli(&args);
    ExitCode::from(code)
}

/// Entry point separated from `main` so CLI behavior is testable.
fn run_cli(args: &[String]) -> u8 {
    let Some(first) = args.first() else {
        return finish(run_command(&[]));
    };
    match first.as_str() {
        "run" => finish(run_command(&args[1..])),
        "install" => finish(install_command(&args[1..])),
        "uninstall" => finish(uninstall_command(&args[1..])),
        "version" | "--version" | "-V" => {
            println!("flclash-rs-helper {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            0
        }
        other if other.starts_with('-') => finish(run_command(args)),
        other => {
            eprintln!("flclash-rs-helper: unknown command '{other}'");
            eprintln!("Run 'flclash-rs-helper help' for usage.");
            2
        }
    }
}

fn finish(result: Result<u8, CliError>) -> u8 {
    match result {
        Ok(code) => code,
        Err(CliError::Usage(message)) => {
            eprintln!("flclash-rs-helper: {message}");
            eprintln!("Run 'flclash-rs-helper help' for usage.");
            2
        }
        Err(CliError::Runtime(message)) => {
            eprintln!("[flclash-rs-helper] error: {message}");
            1
        }
    }
}

/// Splits `--flag=value` into `--flag value`; other arguments are kept as-is.
fn expand_args(args: &[String]) -> Vec<String> {
    let mut expanded = Vec::with_capacity(args.len());
    for arg in args {
        if let Some((name, value)) = arg.split_once('=') {
            if name.starts_with("--") && name.len() > 2 {
                expanded.push(name.to_string());
                expanded.push(value.to_string());
                continue;
            }
        }
        expanded.push(arg.clone());
    }
    expanded
}

fn parse_u32(flag: &str, value: &str) -> Result<u32, CliError> {
    value
        .parse::<u32>()
        .map_err(|_| CliError::usage(format!("{flag}: expected a non-negative integer, got '{value}'")))
}

/// Walks `args` yielding `(flag, Some(value))` for options that take a value,
/// `(flag, None)` for boolean options, and `"<positional>", Some(value)` for
/// anything else. `value_flags` lists the flags that consume the next argument.
fn parse_flags(
    args: &[String],
    value_flags: &[&str],
    bool_flags: &[&str],
) -> Result<Vec<(String, Option<String>)>, CliError> {
    let expanded = expand_args(args);
    let mut parsed = Vec::new();
    let mut index = 0;
    while index < expanded.len() {
        let arg = expanded[index].clone();
        if value_flags.contains(&arg.as_str()) {
            let Some(value) = expanded.get(index + 1) else {
                return Err(CliError::usage(format!("{arg} requires a value")));
            };
            parsed.push((arg, Some(value.clone())));
            index += 2;
            continue;
        }
        if bool_flags.contains(&arg.as_str()) {
            parsed.push((arg, None));
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            return Err(CliError::usage(format!("unknown option '{arg}'")));
        }
        parsed.push(("<positional>".to_string(), Some(arg)));
        index += 1;
        continue;
    }
    Ok(parsed)
}

fn run_command(args: &[String]) -> Result<u8, CliError> {
    let parsed = parse_flags(
        args,
        &[
            "--socket",
            "--owner-uid",
            "--owner-gid",
            "--core",
            "--expected-sha",
        ],
        &["--help", "-h"],
    )?;
    let mut socket: Option<PathBuf> = None;
    let mut owner_uid: Option<u32> = None;
    let mut owner_gid: Option<u32> = None;
    let mut core: Option<PathBuf> = None;
    let mut expected_sha: Option<String> = None;
    for (flag, value) in parsed {
        match flag.as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(0);
            }
            "--socket" => socket = Some(PathBuf::from(value.unwrap_or_default())),
            "--owner-uid" => owner_uid = Some(parse_u32("--owner-uid", &value.unwrap_or_default())?),
            "--owner-gid" => owner_gid = Some(parse_u32("--owner-gid", &value.unwrap_or_default())?),
            "--core" => core = Some(PathBuf::from(value.unwrap_or_default())),
            "--expected-sha" => expected_sha = Some(value.unwrap_or_default()),
            other => return Err(CliError::usage(format!("unknown argument '{other}'"))),
        }
    }

    let helper_bin = std::env::current_exe()
        .map_err(|error| CliError::runtime(format!("cannot determine helper executable path: {error}")))?;
    let socket_path = socket.unwrap_or_else(linux::default_socket_path);
    let (euid, ruid, rgid) = unsafe { (libc::geteuid(), libc::getuid(), libc::getgid()) };
    let env_uid = std::env::var(OWNER_UID_ENV).ok();
    let env_gid = std::env::var(OWNER_GID_ENV).ok();
    let lookup = |uid: u32| resolve_gid_for_uid(uid);
    let (owner_uid, owner_gid) = linux::resolve_run_owner(
        owner_uid,
        owner_gid,
        euid,
        ruid,
        rgid,
        env_uid.as_deref(),
        env_gid.as_deref(),
        &lookup,
    )
    .map_err(CliError::Runtime)?;

    let spec = RunSpec {
        helper_bin,
        socket_path,
        owner_uid,
        owner_gid,
        core_bin: core,
        expected_sha,
    };
    Ok(linux::run(spec) as u8)
}

fn install_command(args: &[String]) -> Result<u8, CliError> {
    let parsed = parse_flags(
        args,
        &["--owner-uid", "--owner-gid", "--unit-dir"],
        &["--no-systemctl", "--help", "-h"],
    )?;
    let mut owner_uid: Option<u32> = None;
    let mut owner_gid: Option<u32> = None;
    let mut unit_dir: Option<PathBuf> = None;
    let mut no_systemctl = false;
    for (flag, value) in parsed {
        match flag.as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(0);
            }
            "--owner-uid" => owner_uid = Some(parse_u32("--owner-uid", &value.unwrap_or_default())?),
            "--owner-gid" => owner_gid = Some(parse_u32("--owner-gid", &value.unwrap_or_default())?),
            "--unit-dir" => unit_dir = Some(PathBuf::from(value.unwrap_or_default())),
            "--no-systemctl" => no_systemctl = true,
            other => return Err(CliError::usage(format!("unknown argument '{other}'"))),
        }
    }
    let helper_bin = std::env::current_exe()
        .map_err(|error| CliError::runtime(format!("cannot determine helper executable path: {error}")))?;
    let options = InstallOptions {
        helper_bin,
        owner_uid,
        owner_gid,
        unit_dir,
        no_systemctl,
    };
    match linux::install(&options) {
        Ok(report) => {
            println!("[flclash-rs-helper] {}", report.message());
            Ok(0)
        }
        Err(message) => Err(CliError::runtime(message)),
    }
}

fn uninstall_command(args: &[String]) -> Result<u8, CliError> {
    let parsed = parse_flags(
        args,
        &["--unit-dir"],
        &["--no-systemctl", "--help", "-h"],
    )?;
    let mut unit_dir: Option<PathBuf> = None;
    let mut no_systemctl = false;
    for (flag, value) in parsed {
        match flag.as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(0);
            }
            "--unit-dir" => unit_dir = Some(PathBuf::from(value.unwrap_or_default())),
            "--no-systemctl" => no_systemctl = true,
            other => return Err(CliError::usage(format!("unknown argument '{other}'"))),
        }
    }
    let options = UninstallOptions {
        unit_dir,
        no_systemctl,
    };
    match linux::uninstall(&options) {
        Ok(report) => {
            for warning in &report.warnings {
                eprintln!("[flclash-rs-helper] warning: {warning}");
            }
            println!("[flclash-rs-helper] {}", report.message());
            Ok(0)
        }
        Err(message) => Err(CliError::runtime(message)),
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn expand_args_splits_inline_values() {
        let args: Vec<String> = ["--socket=/tmp/a=b.sock", "--owner-uid", "1000", "run", "--x"]
            .iter()
            .map(|value| value.to_string())
            .collect();
        assert_eq!(
            expand_args(&args),
            vec![
                "--socket",
                "/tmp/a=b.sock",
                "--owner-uid",
                "1000",
                "run",
                "--x"
            ]
        );
    }

    #[test]
    fn parse_u32_reports_usage_errors() {
        assert_eq!(parse_u32("--owner-uid", "1000").expect("valid uid"), 1000);
        let error = parse_u32("--owner-uid", "abc").expect_err("invalid uid");
        match error {
            CliError::Usage(message) => {
                assert!(message.contains("--owner-uid"), "{message}");
                assert!(message.contains("'abc'"), "{message}");
            }
            other => panic!("expected usage error, got {other:?}"),
        }
    }

    #[test]
    fn parse_flags_handles_values_booleans_and_positionals() {
        let args: Vec<String> = ["--owner-uid=1000", "--no-systemctl", "--unit-dir", "/tmp/u", "extra"]
            .iter()
            .map(|value| value.to_string())
            .collect();
        let parsed = parse_flags(&args, &["--owner-uid", "--unit-dir"], &["--no-systemctl"])
            .expect("valid flags");
        assert_eq!(
            parsed,
            vec![
                ("--owner-uid".to_string(), Some("1000".to_string())),
                ("--no-systemctl".to_string(), None),
                ("--unit-dir".to_string(), Some("/tmp/u".to_string())),
                ("<positional>".to_string(), Some("extra".to_string())),
            ]
        );
    }

    #[test]
    fn parse_flags_rejects_missing_values_and_unknown_options() {
        let missing: Vec<String> = ["--socket"].iter().map(|value| value.to_string()).collect();
        let error = parse_flags(&missing, &["--socket"], &[]).expect_err("missing value");
        match error {
            CliError::Usage(message) => assert!(message.contains("--socket requires a value"), "{message}"),
            other => panic!("expected usage error, got {other:?}"),
        }
        let unknown: Vec<String> = ["--bogus"].iter().map(|value| value.to_string()).collect();
        let error = parse_flags(&unknown, &[], &[]).expect_err("unknown option");
        match error {
            CliError::Usage(message) => assert!(message.contains("--bogus"), "{message}"),
            other => panic!("expected usage error, got {other:?}"),
        }
    }

    #[test]
    fn version_and_help_short_circuit() {
        assert_eq!(run_cli(&["--version".to_string()]), 0);
        assert_eq!(run_cli(&["version".to_string()]), 0);
        assert_eq!(run_cli(&["--help".to_string()]), 0);
        assert_eq!(run_cli(&["help".to_string()]), 0);
        assert_eq!(run_cli(&["run".to_string(), "--help".to_string()]), 0);
        assert_eq!(run_cli(&["install".to_string(), "--help".to_string()]), 0);
        assert_eq!(run_cli(&["uninstall".to_string(), "--help".to_string()]), 0);
    }

    #[test]
    fn unknown_command_and_bad_flags_exit_with_usage_error() {
        assert_eq!(run_cli(&["bogus".to_string()]), 2);
        assert_eq!(run_cli(&["install".to_string(), "--bogus".to_string()]), 2);
        assert_eq!(run_cli(&["run".to_string(), "--owner-uid".to_string()]), 2);
        assert_eq!(
            run_cli(&["run".to_string(), "--owner-uid".to_string(), "x".to_string()]),
            2
        );
        assert_eq!(
            run_cli(&["install".to_string(), "--owner-uid".to_string(), "x".to_string()]),
            2
        );
    }

    #[test]
    fn run_requires_owner_uid_when_running_as_root() {
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        // Root without an owner: refused before the daemon or socket is touched.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let socket = dir.path().join("helper.sock");
        let socket_text = socket.to_str().expect("socket path").to_string();
        let args = vec![
            "run".to_string(),
            "--socket".to_string(),
            socket_text,
        ];
        assert_eq!(run_cli(&args), 1);
        assert!(!socket.exists());
    }

    #[test]
    fn install_non_root_reports_root_error() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::TempDir::new().expect("tempdir");
        let unit_dir = dir.path().join("systemd");
        let args: Vec<String> = [
            "install",
            "--owner-uid",
            "1000",
            "--owner-gid",
            "1000",
            "--unit-dir",
            unit_dir.to_str().expect("unit dir"),
            "--no-systemctl",
        ]
        .iter()
        .map(|value| value.to_string())
        .collect();
        assert_eq!(run_cli(&args), 1);
        assert!(!unit_dir.join("flclash-rs-helper.service").exists());
    }

    #[test]
    fn uninstall_with_unit_dir_works_non_root() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::TempDir::new().expect("tempdir");
        let unit_dir = dir.path().join("systemd");
        let unit_path = linux::write_unit_file(
            &unit_dir,
            &linux::render_unit(std::path::Path::new("/usr/lib/flclash-rs/flclash-rs-helper"), 1000, 1000),
        )
        .expect("write unit");
        let args: Vec<String> = [
            "uninstall",
            "--unit-dir",
            unit_dir.to_str().expect("unit dir"),
            "--no-systemctl",
        ]
        .iter()
        .map(|value| value.to_string())
        .collect();
        assert_eq!(run_cli(&args), 0);
        assert!(!unit_path.exists());
    }
}
