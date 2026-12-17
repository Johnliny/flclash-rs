//! XDG autostart entry management.
//!
//! Writes `$XDG_CONFIG_HOME/autostart/flclash-rs.desktop` (falling back to
//! `~/.config/autostart/flclash-rs.desktop`), following the freedesktop.org
//! Desktop Entry specification so GNOME / KDE / XFCE pick the entry up.
//! `XDG_CONFIG_HOME` is honored directly (including in tests).

use std::path::{Path, PathBuf};

use crate::error::{CoreError, Result};
use crate::paths::Paths;

/// File name of the autostart entry inside the `autostart` directory.
pub const DESKTOP_FILE_NAME: &str = "flclash-rs.desktop";

const APP_NAME: &str = "FlClash RS";

/// `$XDG_CONFIG_HOME/autostart`, falling back to `~/.config/autostart`.
fn autostart_dir() -> Option<PathBuf> {
    let config_home = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => match std::env::var_os("HOME") {
            Some(home) if !home.is_empty() => PathBuf::from(home).join(".config"),
            _ => return None,
        },
    };
    Some(config_home.join("autostart"))
}

fn desktop_path() -> Option<PathBuf> {
    autostart_dir().map(|dir| dir.join(DESKTOP_FILE_NAME))
}

/// Whether the autostart entry exists and is not disabled.
///
/// A missing entry, an unreadable entry, an entry with `Hidden=true` or one
/// with `X-GNOME-Autostart-enabled=false` all count as "not enabled".
pub fn is_enabled() -> bool {
    let Some(path) = desktop_path() else {
        return false;
    };
    match std::fs::read_to_string(&path) {
        Ok(content) => !is_disabled_in(&content),
        Err(_) => false,
    }
}

/// Create (or replace) the autostart entry.
///
/// The `Exec` line points at `exe` and gets `--minimized` appended when
/// `minimized` is true. Arguments are quoted according to the Desktop Entry
/// specification, so paths with spaces or shell metacharacters are safe.
pub fn enable(paths: &Paths, exe: &Path, minimized: bool) -> Result<()> {
    let Some(dir) = autostart_dir() else {
        return Err(CoreError::other(
            "cannot determine autostart directory: neither XDG_CONFIG_HOME nor HOME is set",
        ));
    };
    let exe_str = exe
        .to_str()
        .ok_or_else(|| CoreError::other("executable path is not valid UTF-8"))?;
    let content = build_desktop_entry(exe_str, minimized, paths.icon_png().as_deref())?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(DESKTOP_FILE_NAME);
    // Write through a temporary file in the same directory and rename, so a
    // crash can never leave a truncated autostart entry behind.
    let tmp = dir.join(format!(".{DESKTOP_FILE_NAME}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, content.as_bytes())?;
    match std::fs::rename(&tmp, &path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(err.into())
        }
    }
}

/// Remove the autostart entry. A missing entry is not an error.
pub fn disable() -> Result<()> {
    let Some(path) = desktop_path() else {
        return Ok(());
    };
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Parse an existing autostart entry and report whether it is disabled.
fn is_disabled_in(content: &str) -> bool {
    let mut in_entry = false;
    let mut hidden = false;
    let mut autostart_enabled = true;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("Hidden") {
            hidden = value.eq_ignore_ascii_case("true");
        } else if key.eq_ignore_ascii_case("X-GNOME-Autostart-enabled") {
            autostart_enabled = !value.eq_ignore_ascii_case("false");
        }
    }
    hidden || !autostart_enabled
}

/// Build the `.desktop` file content for `exe`.
///
/// Separate from [`enable`] so the exact text (including escaping) can be
/// unit-tested without touching the filesystem.
fn build_desktop_entry(exe: &str, minimized: bool, icon: Option<&Path>) -> Result<String> {
    let exec = build_exec_value(exe, minimized)?;
    // The general string escape rule (backslash doubling) is applied before
    // the Exec quoting rule, so escape the finished Exec value once more.
    let exec_field = escape_desktop_string(&exec);
    let mut out = String::new();
    out.push_str("[Desktop Entry]\n");
    out.push_str("Type=Application\n");
    out.push_str("Version=1.0\n");
    out.push_str(&format!("Name={APP_NAME}\n"));
    out.push_str(&format!("Comment={APP_NAME} proxy client\n"));
    out.push_str(&format!("Exec={exec_field}\n"));
    if let Some(icon) = icon {
        if let Some(icon) = icon.to_str() {
            out.push_str(&format!("Icon={}\n", escape_desktop_string(icon)));
        }
    }
    out.push_str("Terminal=false\n");
    out.push_str("Categories=Network;Utility;\n");
    out.push_str("StartupNotify=false\n");
    out.push_str("X-GNOME-Autostart-enabled=true\n");
    Ok(out)
}

/// Build the specification-level `Exec` value: one quoted argument for the
/// executable, optionally followed by `--minimized`.
fn build_exec_value(exe: &str, minimized: bool) -> Result<String> {
    if exe.is_empty() {
        return Err(CoreError::other("executable path is empty"));
    }
    if exe.contains(['\n', '\r', '\0']) {
        return Err(CoreError::other(
            "executable path contains control characters and cannot be used in a desktop entry",
        ));
    }
    let mut value = quote_exec_arg(exe);
    if minimized {
        value.push_str(" --minimized");
    }
    Ok(value)
}

/// Quote one `Exec` argument according to the Desktop Entry specification:
/// the argument is wrapped in double quotes and `"`, `` ` ``, `$` and `\` are
/// backslash-escaped; `%` is doubled so it is not treated as a field code.
fn quote_exec_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '`' => out.push_str("\\`"),
            '$' => out.push_str("\\$"),
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Escape a value according to the Desktop Entry "string" value rules
/// (backslash, newline, tab and carriage return).
fn escape_desktop_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::test_support::env_lock;

    /// Run `f` with `XDG_CONFIG_HOME` pointed at `dir` and `HOME` pointed at a
    /// scratch directory, restoring both afterwards.
    fn with_config_home<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
        let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
        let prev_home = std::env::var_os("HOME");
        std::env::set_var("XDG_CONFIG_HOME", dir);
        std::env::set_var("HOME", dir.join("home"));
        let result = f();
        match prev_xdg {
            Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        match prev_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        result
    }

    fn test_paths(assets_dir: Option<PathBuf>) -> Paths {
        let mut paths = Paths::discover();
        paths.assets_dir = assets_dir;
        paths
    }

    fn read_entry(config_home: &Path) -> String {
        std::fs::read_to_string(config_home.join("autostart").join(DESKTOP_FILE_NAME))
            .expect("autostart entry should exist")
    }

    #[test]
    fn enable_writes_a_valid_desktop_entry() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        with_config_home(dir.path(), || {
            let paths = test_paths(None);
            assert!(!is_enabled(), "nothing should be enabled before enable()");
            enable(&paths, Path::new("/usr/bin/flclash"), false).expect("enable");
            assert!(is_enabled());
            let entry = read_entry(dir.path());
            assert!(entry.starts_with("[Desktop Entry]\n"));
            assert!(entry.contains("Type=Application\n"));
            assert!(entry.contains("Name=FlClash RS\n"));
            assert!(entry.contains("Exec=\"/usr/bin/flclash\"\n"));
            assert!(!entry.contains("--minimized"));
            assert!(entry.contains("Terminal=false\n"));
            assert!(entry.contains("X-GNOME-Autostart-enabled=true\n"));
            assert!(!entry.contains("Icon="), "no icon when assets are absent");
            assert_eq!(
                dir.path().join("autostart").join(DESKTOP_FILE_NAME),
                desktop_path().expect("desktop path")
            );
        });
    }

    #[test]
    fn enable_minimized_appends_the_flag() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        with_config_home(dir.path(), || {
            let paths = test_paths(None);
            enable(&paths, Path::new("/usr/bin/flclash"), true).expect("enable");
            let entry = read_entry(dir.path());
            assert!(
                entry.contains("Exec=\"/usr/bin/flclash\" --minimized\n"),
                "unexpected entry:\n{entry}"
            );
        });
    }

    #[test]
    fn enable_includes_icon_when_assets_exist() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        with_config_home(dir.path(), || {
            let assets = dir.path().join("assets");
            std::fs::create_dir_all(assets.join("images")).expect("mkdir");
            let icon = assets.join("images").join("icon.png");
            std::fs::write(&icon, b"not-a-real-png").expect("write icon");
            let paths = test_paths(Some(assets));
            enable(&paths, Path::new("/usr/bin/flclash"), false).expect("enable");
            let entry = read_entry(dir.path());
            let expected = format!("Icon={}\n", icon.display());
            assert!(entry.contains(&expected), "unexpected entry:\n{entry}");
        });
    }

    #[test]
    fn disable_removes_the_entry_and_is_idempotent() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        with_config_home(dir.path(), || {
            let paths = test_paths(None);
            enable(&paths, Path::new("/usr/bin/flclash"), false).expect("enable");
            assert!(is_enabled());
            disable().expect("disable");
            assert!(!is_enabled());
            assert!(!dir
                .path()
                .join("autostart")
                .join(DESKTOP_FILE_NAME)
                .exists());
            disable().expect("disable again is fine");
        });
    }

    #[test]
    fn disabled_entries_are_not_reported_as_enabled() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        with_config_home(dir.path(), || {
            let paths = test_paths(None);
            enable(&paths, Path::new("/usr/bin/flclash"), false).expect("enable");
            let path = dir.path().join("autostart").join(DESKTOP_FILE_NAME);
            let entry = std::fs::read_to_string(&path).expect("read");
            std::fs::write(
                &path,
                entry.replace(
                    "X-GNOME-Autostart-enabled=true",
                    "X-GNOME-Autostart-enabled=false",
                ),
            )
            .expect("write");
            assert!(!is_enabled(), "X-GNOME-Autostart-enabled=false disables");
            std::fs::write(&path, format!("{entry}Hidden=true\n")).expect("write");
            assert!(!is_enabled(), "Hidden=true disables");
        });
    }

    #[test]
    fn parse_disabled_entries() {
        assert!(!is_disabled_in(
            "[Desktop Entry]\nType=Application\nExec=\"/usr/bin/flclash\"\n"
        ));
        assert!(is_disabled_in(
            "[Desktop Entry]\nHidden=true\nX-GNOME-Autostart-enabled=true\n"
        ));
        assert!(is_disabled_in(
            "[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"
        ));
        assert!(!is_disabled_in("[Desktop Entry]\nHidden = false\n"));
        // The Desktop Entry spec ignores spaces around '='.
        assert!(is_disabled_in(
            "[Desktop Entry]\nX-GNOME-Autostart-enabled= false \n"
        ));
        assert!(is_disabled_in("[Desktop Entry]\n  Hidden = true  \n"));
        // Keys outside [Desktop Entry] are ignored.
        assert!(!is_disabled_in(
            "[Other]\nHidden=true\n[Desktop Entry]\nType=Application\n"
        ));
        // Missing group: not disabled.
        assert!(!is_disabled_in("Type=Application\n"));
    }

    #[test]
    fn exec_quoting_follows_the_desktop_entry_spec() {
        let entry = build_desktop_entry("/opt/My Apps/flclash", false, None).expect("entry");
        assert!(
            entry.contains("Exec=\"/opt/My Apps/flclash\"\n"),
            "unexpected entry:\n{entry}"
        );

        // `$` is backslash-escaped in the Exec value and the backslash is then
        // doubled by the general string escaping rule.
        let entry = build_desktop_entry("/opt/a$b/flclash", false, None).expect("entry");
        assert!(
            entry.contains("Exec=\"/opt/a\\\\$b/flclash\"\n"),
            "unexpected entry:\n{entry}"
        );

        // Literal `%` becomes `%%` so it is not expanded as a field code.
        let entry = build_desktop_entry("/opt/100%/flclash", true, None).expect("entry");
        assert!(
            entry.contains("Exec=\"/opt/100%%/flclash\" --minimized\n"),
            "unexpected entry:\n{entry}"
        );

        // Double quote: Exec value has `\"`, file text has `\\"`.
        let entry = build_desktop_entry("/opt/a\"b/flclash", false, None).expect("entry");
        assert!(
            entry.contains("Exec=\"/opt/a\\\\\"b/flclash\"\n"),
            "unexpected entry:\n{entry}"
        );

        // Backslash: Exec value has `\\`, file text has `\\\\`.
        let entry = build_desktop_entry("/opt/a\\b/flclash", false, None).expect("entry");
        assert!(
            entry.contains("Exec=\"/opt/a\\\\\\\\b/flclash\"\n"),
            "unexpected entry:\n{entry}"
        );
    }

    #[test]
    fn exec_rejects_empty_and_control_character_paths() {
        assert!(build_exec_value("", false).is_err());
        assert!(build_exec_value("/opt/a\nb/flclash", false).is_err());
        assert!(build_exec_value("/opt/a\rb/flclash", false).is_err());
        assert!(build_exec_value("/opt/a\0b/flclash", false).is_err());
        assert_eq!(
            build_exec_value("/usr/bin/flclash", false).expect("exec"),
            "\"/usr/bin/flclash\""
        );
        assert_eq!(
            build_exec_value("/usr/bin/flclash", true).expect("exec"),
            "\"/usr/bin/flclash\" --minimized"
        );
    }

    #[test]
    fn missing_config_home_is_handled_gracefully() {
        let _guard = env_lock();
        let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
        let prev_home = std::env::var_os("HOME");
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::remove_var("HOME");
        let result = (|| {
            let paths = test_paths(None);
            assert!(!is_enabled());
            let enable_result = enable(&paths, Path::new("/usr/bin/flclash"), false);
            assert!(enable_result.is_err());
            assert!(disable().is_ok());
        })();
        match prev_xdg {
            Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        match prev_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        result
    }

    #[test]
    fn empty_xdg_config_home_falls_back_to_home() {
        let _guard = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
        let prev_home = std::env::var_os("HOME");
        std::env::set_var("XDG_CONFIG_HOME", "");
        std::env::set_var("HOME", dir.path());
        let result = (|| {
            assert_eq!(
                desktop_path().expect("path"),
                dir.path()
                    .join(".config")
                    .join("autostart")
                    .join(DESKTOP_FILE_NAME)
            );
        })();
        match prev_xdg {
            Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        match prev_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        result
    }
}
