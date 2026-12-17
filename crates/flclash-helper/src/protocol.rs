//! Wire protocol shared by the privileged helper daemon and its host client.
//!
//! Transport: HTTP/1.1 over a Unix domain socket (one request per connection,
//! `Connection: close`). Every message carries the
//! [`HELPER_PROTOCOL_HEADER`] header with [`HELPER_PROTOCOL_VERSION`]; bodies
//! are JSON. The daemon only accepts connections whose peer UID equals the
//! user who installed it (see the helper's `hub` module).

use serde::{Deserialize, Serialize};

/// Version of the helper protocol. Bump whenever a request/response shape or a
/// security check changes.
pub const HELPER_PROTOCOL_VERSION: u32 = 1;

/// Header carrying the protocol version in both directions.
pub const HELPER_PROTOCOL_HEADER: &str = "x-flclash-helper-protocol";

/// File name of the helper binary.
pub const HELPER_BIN_NAME: &str = "flclash-rs-helper";

/// File name of the Concord core binary started by the helper.
pub const CORE_BIN_NAME: &str = "concord";

/// Default Unix socket the helper listens on.
pub const HELPER_SOCKET_PATH: &str = "/run/flclash-rs/helper.sock";

/// Directory holding the helper socket (systemd `RuntimeDirectory=flclash-rs`).
pub const HELPER_RUNTIME_DIR: &str = "/run/flclash-rs";

/// systemd unit name installed by `flclash-rs-helper install`.
pub const HELPER_UNIT_NAME: &str = "flclash-rs-helper.service";

/// Default systemd unit path.
pub const HELPER_UNIT_PATH: &str = "/etc/systemd/system/flclash-rs-helper.service";

/// Environment variable carrying the owner UID in the systemd unit. The helper
/// refuses to talk to any other local user.
pub const OWNER_UID_ENV: &str = "FLCLASH_HELPER_OWNER_UID";

/// Environment variable carrying the owner GID in the systemd unit.
pub const OWNER_GID_ENV: &str = "FLCLASH_HELPER_OWNER_GID";

/// Compile-time pin of the expected core SHA-256 (hex, lowercase).
pub const CORE_SHA256_ENV: &str = "FLCLASH_RS_CORE_SHA256";

/// Maximum accepted JSON body size.
pub const MAX_BODY_BYTES: usize = 4096;

/// `GET /ping` response: identifies the helper and the core it is pinned to.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PingResponse {
    pub protocol: u32,
    pub version: String,
    pub core_sha256: String,
    pub core_path: String,
}

/// `POST /start` request: the host names the socket it listens on and the
/// one-time token the core must present on stdin.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StartRequest {
    pub address: String,
    pub token: String,
}

/// `POST /start` response: helper-managed session identity and core PID.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StartResponse {
    pub session_id: String,
    pub pid: u32,
    pub core_sha256: String,
}

/// `POST /stop` request.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StopRequest {
    pub session_id: String,
}

/// `POST /stop` response. `stopped` is false when the session was unknown or
/// had already exited.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct StopResponse {
    pub session_id: String,
    pub stopped: bool,
}

/// Error payload used for every non-2xx response.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ErrorResponse {
    pub error: String,
    pub code: String,
}

/// Default error code for malformed requests.
pub const CODE_BAD_REQUEST: &str = "bad_request";
/// The helper protocol header was missing or named another version.
pub const CODE_PROTOCOL_MISMATCH: &str = "protocol_mismatch";
/// The connecting user is not the user who installed the helper.
pub const CODE_FORBIDDEN: &str = "forbidden";
/// The requested core is not the pinned core.
pub const CODE_CORE_MISMATCH: &str = "core_mismatch";
/// Failed to start the core.
pub const CODE_START_FAILED: &str = "start_failed";
/// Internal helper failure.
pub const CODE_INTERNAL: &str = "internal";
/// Unknown route.
pub const CODE_NOT_FOUND: &str = "not_found";

/// Validate the `address` a host asks the helper to bind the core to.
///
/// The address is the host's IPC socket: it must be an absolute socket path in
/// the owner's runtime directory, named `flclash-rs-core*.sock`. This keeps a
/// compromised host request from pointing the root core at an arbitrary file.
pub fn validate_address(address: &str, owner_uid: u32) -> Result<(), String> {
    if address.is_empty() || address.contains('\0') {
        return Err("address is empty or contains NUL".into());
    }
    if address.contains("..") {
        return Err("address must not contain '..'".into());
    }
    let path = std::path::Path::new(address);
    if !path.is_absolute() {
        return Err("address must be absolute".into());
    }
    let expected_dir = format!("/run/user/{owner_uid}");
    let dir = path.parent().and_then(|p| p.to_str()).unwrap_or("");
    if dir != expected_dir {
        return Err(format!("address must live under {expected_dir}/"));
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !name.starts_with("flclash-rs-core") || !name.ends_with(".sock") || name.contains('/') {
        return Err("address must be named flclash-rs-core*.sock".into());
    }
    Ok(())
}

/// Validate a session token: exactly 32 lowercase hex digits (the format
/// `flclash_core::ipc::generate_token` produces and Concord expects).
pub fn validate_token(token: &str) -> Result<(), String> {
    let valid = token.len() == 32
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if valid {
        Ok(())
    } else {
        Err("token must be 32 lowercase hex digits".into())
    }
}

/// Validate a helper session id: exactly 32 lowercase hex digits.
pub fn validate_session_id(id: &str) -> Result<(), String> {
    let valid = id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if valid {
        Ok(())
    } else {
        Err("session id must be 32 lowercase hex digits".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_validation_accepts_owner_runtime_sockets() {
        assert!(validate_address("/run/user/1000/flclash-rs-core.sock", 1000).is_ok());
        assert!(validate_address("/run/user/1000/flclash-rs-core-1234.sock", 1000).is_ok());
        assert!(validate_address("/run/user/1000/flclash-rs-core.sock", 1001).is_err());
        assert!(validate_address("/run/user/1000/other.sock", 1000).is_err());
        assert!(validate_address("/run/user/1000/sub/flclash-rs-core.sock", 1000).is_err());
        assert!(validate_address("/tmp/flclash-rs-core.sock", 1000).is_err());
        assert!(validate_address("relative/flclash-rs-core.sock", 1000).is_err());
        assert!(validate_address("/run/user/1000/../1000/flclash-rs-core.sock", 1000).is_err());
    }

    #[test]
    fn token_and_session_validation_is_strict_hex() {
        let ok = "0123456789abcdef0123456789abcdef";
        assert!(validate_token(ok).is_ok());
        assert!(validate_session_id(ok).is_ok());
        assert!(validate_token("0123456789ABCDEF0123456789abcdef").is_err());
        assert!(validate_token("short").is_err());
        assert!(validate_token(&"g".repeat(32)).is_err());
        assert!(validate_session_id(&"a".repeat(31)).is_err());
    }

    #[test]
    fn wire_shapes_round_trip() {
        let ping = PingResponse {
            protocol: HELPER_PROTOCOL_VERSION,
            version: "0.1.0".into(),
            core_sha256: "ab".repeat(32),
            core_path: "/usr/lib/flclash-rs/concord".into(),
        };
        let text = serde_json::to_string(&ping).unwrap();
        assert_eq!(serde_json::from_str::<PingResponse>(&text).unwrap(), ping);

        let start = StartRequest {
            address: "/run/user/1000/flclash-rs-core.sock".into(),
            token: "cd".repeat(16),
        };
        let text = serde_json::to_string(&start).unwrap();
        assert_eq!(serde_json::from_str::<StartRequest>(&text).unwrap(), start);
        assert!(text.contains("\"address\""));
        assert!(text.contains("\"token\""));
    }
}
