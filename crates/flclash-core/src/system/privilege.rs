//! Runtime privilege detection.
//!
//! Creating and configuring a TUN device needs either `root` (effective UID 0)
//! or the `CAP_NET_ADMIN` capability in the process's effective set (for
//! example when the binary is started with `setcap cap_net_admin+ep`). The
//! settings UI uses [`status`] to explain why TUN mode may not take effect
//! instead of letting the core fail with an opaque error.
//!
//! Detection is intentionally read-only and best-effort: it reads
//! `/proc/self/status` (Linux), and if that is unreadable it falls back to
//! "root iff euid == 0". It never panics and never blocks.

use std::fs;

/// Path of the process status file exposing `CapEff:` on Linux.
const PROC_SELF_STATUS: &str = "/proc/self/status";

/// `CAP_NET_ADMIN` capability number (bit 12 in a capability set).
const CAP_NET_ADMIN_BIT: u32 = 12;

/// `CAP_NET_ADMIN` mask inside a 64-bit capability set.
const CAP_NET_ADMIN: u64 = 1u64 << CAP_NET_ADMIN_BIT;

/// Number of hex digits in a `/proc/self/status` capability mask.
const CAP_EFF_HEX_DIGITS: usize = 16;

/// How privileged the current process is with respect to TUN configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivilegeLevel {
    /// Effective UID is 0 (running as root).
    Root,
    /// Not root, but `CAP_NET_ADMIN` is in the effective capability set.
    CapNetAdmin,
    /// Neither root nor `CAP_NET_ADMIN`: TUN mode cannot be configured.
    Unprivileged,
}

/// Snapshot of the current process's privilege state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrivilegeStatus {
    /// Effective user ID of the process (`libc::geteuid()`).
    pub euid: u32,
    /// Whether `CAP_NET_ADMIN` is effective (true for root as well).
    pub has_net_admin: bool,
    /// Root when euid == 0; CapNetAdmin when not root but CAP_NET_ADMIN effective; else Unprivileged.
    pub level: PrivilegeLevel,
}

/// Inspect the current process: euid via `libc::geteuid()` (or /proc/self/status Uid),
/// CAP_NET_ADMIN (bit 12) in the effective capability set from `/proc/self/status` `CapEff:`.
///
/// Never panics: if `/proc/self/status` cannot be read the result falls back to
/// "root iff euid == 0" with `has_net_admin == (euid == 0)`.
pub fn status() -> PrivilegeStatus {
    let euid = current_euid();
    let cap_eff = read_cap_eff();
    detect(euid, cap_eff)
}

/// True when the process can create/configure a TUN device (root or CAP_NET_ADMIN).
pub fn can_configure_tun() -> bool {
    status().level != PrivilegeLevel::Unprivileged
}

/// Short human-readable label for logs: e.g. "root", "cap_net_admin", "unprivileged".
pub fn label(level: PrivilegeLevel) -> &'static str {
    match level {
        PrivilegeLevel::Root => "root",
        PrivilegeLevel::CapNetAdmin => "cap_net_admin",
        PrivilegeLevel::Unprivileged => "unprivileged",
    }
}

/// Effective user ID of the current process.
fn current_euid() -> u32 {
    // SAFETY: `geteuid(2)` is always safe and has no preconditions.
    unsafe { libc::geteuid() as u32 }
}

/// Effective capability mask of the current process, or `None` when it cannot
/// be determined (`/proc` not mounted, permission denied, unparsable value).
fn read_cap_eff() -> Option<u64> {
    let text = fs::read_to_string(PROC_SELF_STATUS).ok()?;
    parse_cap_eff(&text)
}

/// Parse the effective capability mask from `CapEff:` in `/proc/self/status`
/// text, or from a bare capability mask (16 hex digits, optionally `0x`-prefixed).
///
/// Returns `None` when the value is missing, not exactly 16 hex digits, or
/// otherwise unparsable.
pub(crate) fn parse_cap_eff(text: &str) -> Option<u64> {
    // Accept either the whole status file (or the `CapEff:` line) or a bare
    // mask so callers and tests can use whichever they have at hand.
    let value = match text.split_once("CapEff:") {
        Some((_, after)) => after.lines().next().unwrap_or("").trim(),
        None => text.trim(),
    };
    let digits = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    if digits.len() != CAP_EFF_HEX_DIGITS || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

/// True when bit 12 (`CAP_NET_ADMIN`) is set in the capability mask `caps`.
pub(crate) fn has_net_admin_in(caps: u64) -> bool {
    caps & CAP_NET_ADMIN != 0
}

/// Combine euid and the effective capability mask (when readable) into a
/// [`PrivilegeStatus`].
///
/// Root always counts as having `CAP_NET_ADMIN` (root can configure TUN
/// devices even in environments where `/proc` is unavailable or the effective
/// set is empty); without `/proc` data, non-root processes are reported as
/// unprivileged.
fn detect(euid: u32, cap_eff: Option<u64>) -> PrivilegeStatus {
    if euid == 0 {
        return PrivilegeStatus {
            euid,
            has_net_admin: true,
            level: PrivilegeLevel::Root,
        };
    }
    let has_net_admin = cap_eff.is_some_and(has_net_admin_in);
    let level = if has_net_admin {
        PrivilegeLevel::CapNetAdmin
    } else {
        PrivilegeLevel::Unprivileged
    };
    PrivilegeStatus {
        euid,
        has_net_admin,
        level,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cap_eff_accepts_16_hex_digits() {
        assert_eq!(parse_cap_eff("0000000000000000"), Some(0));
        assert_eq!(parse_cap_eff("0000000000001000"), Some(0x1000));
        assert_eq!(parse_cap_eff("000001ffffffffff"), Some(0x1ff_ffff_ffff));
        assert_eq!(parse_cap_eff("ffffffffffffffff"), Some(u64::MAX));
    }

    #[test]
    fn parse_cap_eff_accepts_proc_status_text_and_cap_eff_line() {
        let status = "\
Name:\tflclash
Uid:\t1000\t1000\t1000\t1000
CapInh:\t0000000000000000
CapPrm:\t0000000000001000
CapEff:\t0000000000001000
CapBnd:\t000001ffffffffff
";
        assert_eq!(parse_cap_eff(status), Some(0x1000));
        assert_eq!(
            parse_cap_eff("CapEff:\t000001ffffffffff\n"),
            Some(0x1ff_ffff_ffff)
        );
        assert_eq!(parse_cap_eff("CapEff: 0000000000000000"), Some(0));
    }

    #[test]
    fn parse_cap_eff_tolerates_surrounding_whitespace_and_0x_prefix() {
        assert_eq!(parse_cap_eff("  0000000000001000 \n"), Some(0x1000));
        assert_eq!(parse_cap_eff("0x0000000000001000"), Some(0x1000));
        assert_eq!(parse_cap_eff("0X0000000000001000"), Some(0x1000));
    }

    #[test]
    fn parse_cap_eff_rejects_malformed_values() {
        for bad in [
            "",
            "   ",
            "1000",
            "000000000000100",
            "00000000000010000",
            "00000000000010g0",
            "zzzzzzzzzzzzzzzz",
            "-000000000000001",
            "CapEff:\t\n",
            "CapEff:\tnope\n",
            "0x",
            "0x1000",
            "0x00000000000010000",
        ] {
            assert_eq!(parse_cap_eff(bad), None, "input {bad:?} must be rejected");
        }
    }

    #[test]
    fn has_net_admin_in_checks_bit_12() {
        // Values from the task contract.
        let cases = [
            ("0000000000000000", false),
            ("0000000000001000", true),
            ("000001ffffffffff", true),
            ("0000000000000fff", false),
        ];
        for (mask, expected) in cases {
            let caps = parse_cap_eff(mask).expect("valid mask");
            assert_eq!(has_net_admin_in(caps), expected, "mask {mask}");
        }
    }

    #[test]
    fn has_net_admin_in_ignores_neighbouring_bits() {
        assert!(!has_net_admin_in(0));
        assert!(
            !has_net_admin_in(1 << 11),
            "CAP_NET_BROADCAST (bit 11) is not enough"
        );
        assert!(
            !has_net_admin_in(1 << 13),
            "CAP_NET_RAW (bit 13) is not enough"
        );
        assert!(has_net_admin_in(1 << 12));
        assert!(has_net_admin_in((1 << 12) | (1 << 13)));
        assert!(has_net_admin_in(u64::MAX));
    }

    #[test]
    fn label_matches_contract_examples() {
        assert_eq!(label(PrivilegeLevel::Root), "root");
        assert_eq!(label(PrivilegeLevel::CapNetAdmin), "cap_net_admin");
        assert_eq!(label(PrivilegeLevel::Unprivileged), "unprivileged");
    }

    #[test]
    fn detect_root_is_always_root_with_net_admin() {
        for cap_eff in [None, Some(0), Some(0x1000), Some(u64::MAX)] {
            let s = detect(0, cap_eff);
            assert_eq!(s.euid, 0);
            assert_eq!(s.level, PrivilegeLevel::Root, "cap_eff={cap_eff:?}");
            assert!(
                s.has_net_admin,
                "root must count as CAP_NET_ADMIN (cap_eff={cap_eff:?})"
            );
        }
    }

    #[test]
    fn detect_non_root_uses_effective_capabilities() {
        let with_cap = detect(1000, Some(0x1000));
        assert_eq!(
            with_cap,
            PrivilegeStatus {
                euid: 1000,
                has_net_admin: true,
                level: PrivilegeLevel::CapNetAdmin,
            }
        );

        let full = detect(1000, Some(0x1ff_ffff_ffff));
        assert_eq!(full.level, PrivilegeLevel::CapNetAdmin);
        assert!(full.has_net_admin);

        let without_cap = detect(1000, Some(0));
        assert_eq!(
            without_cap,
            PrivilegeStatus {
                euid: 1000,
                has_net_admin: false,
                level: PrivilegeLevel::Unprivileged,
            }
        );

        // Neighbouring capability bits must not grant CAP_NET_ADMIN.
        let other_caps = detect(1000, Some((1 << 11) | (1 << 13)));
        assert_eq!(other_caps.level, PrivilegeLevel::Unprivileged);
        assert!(!other_caps.has_net_admin);
    }

    #[test]
    fn detect_non_root_without_proc_data_is_unprivileged() {
        let s = detect(1000, None);
        assert_eq!(s.euid, 1000);
        assert!(!s.has_net_admin);
        assert_eq!(s.level, PrivilegeLevel::Unprivileged);
    }

    #[test]
    fn status_is_internally_consistent() {
        let s = status();
        // SAFETY: `geteuid(2)` is always safe and has no preconditions.
        let expected_euid = unsafe { libc::geteuid() } as u32;
        assert_eq!(s.euid, expected_euid, "euid must come from geteuid()");

        // level == Root iff euid == 0.
        assert_eq!(
            s.level == PrivilegeLevel::Root,
            s.euid == 0,
            "Root level must be used exactly when euid == 0 (got {s:?})"
        );

        if s.euid == 0 {
            assert!(
                s.has_net_admin,
                "root must report CAP_NET_ADMIN (got {s:?})"
            );
            assert_eq!(s.level, PrivilegeLevel::Root);
        } else if s.has_net_admin {
            assert_eq!(s.level, PrivilegeLevel::CapNetAdmin, "got {s:?}");
        } else {
            assert_eq!(s.level, PrivilegeLevel::Unprivileged, "got {s:?}");
        }
    }

    #[test]
    fn status_never_panics_and_matches_can_configure_tun() {
        let s = status();
        // Calling repeatedly must be stable and safe (e.g. from the GUI thread).
        for _ in 0..8 {
            assert_eq!(status(), s);
        }
        assert_eq!(
            can_configure_tun(),
            s.level != PrivilegeLevel::Unprivileged,
            "can_configure_tun must mirror root or CAP_NET_ADMIN (got {s:?})"
        );
        assert_eq!(
            can_configure_tun(),
            s.euid == 0 || s.has_net_admin,
            "can_configure_tun must mirror euid == 0 or has_net_admin (got {s:?})"
        );
    }
}
