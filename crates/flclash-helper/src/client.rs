//! Blocking HTTP-over-Unix-socket client for the privileged helper.
//!
//! Used by the desktop host to check whether the helper is ready and to ask it
//! to start / stop the core. All calls are synchronous with explicit timeouts
//! because the engine calls them from its worker thread.

use std::fmt;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::protocol::{
    ErrorResponse, PingResponse, StartRequest, StartResponse, StopRequest, StopResponse,
    HELPER_PROTOCOL_HEADER, HELPER_PROTOCOL_VERSION,
};

/// Errors returned by [`HelperClient`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperClientError {
    /// The helper could not be reached (missing or stale socket, refused,
    /// timeout, I/O error).
    Unavailable(String),
    /// The helper answered, but not with a valid helper-protocol response.
    Protocol(String),
    /// The helper rejected the request with an application error.
    Rejected { code: String, message: String },
}

impl fmt::Display for HelperClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HelperClientError::Unavailable(message) => write!(f, "helper unavailable: {message}"),
            HelperClientError::Protocol(message) => write!(f, "helper protocol error: {message}"),
            HelperClientError::Rejected { code, message } => {
                write!(f, "helper rejected request ({code}): {message}")
            }
        }
    }
}

impl std::error::Error for HelperClientError {}

/// Sync client bound to one helper socket path.
#[derive(Clone, Debug)]
pub struct HelperClient {
    socket: PathBuf,
}

impl HelperClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// `GET /ping`: returns the helper identity and the core it is pinned to.
    pub fn ping(&self, timeout: Duration) -> Result<PingResponse, HelperClientError> {
        self.json_request("GET", "/ping", None::<&()>, timeout)
    }

    /// `POST /start`: asks the privileged helper to spawn the core for the
    /// given host socket address and session token.
    pub fn start(
        &self,
        request: &StartRequest,
        timeout: Duration,
    ) -> Result<StartResponse, HelperClientError> {
        self.json_request("POST", "/start", Some(request), timeout)
    }

    /// `POST /stop`: stops the helper-managed core for `session_id`.
    pub fn stop(
        &self,
        request: &StopRequest,
        timeout: Duration,
    ) -> Result<StopResponse, HelperClientError> {
        self.json_request("POST", "/stop", Some(request), timeout)
    }

    fn json_request<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&impl Serialize>,
        timeout: Duration,
    ) -> Result<T, HelperClientError> {
        let body_bytes = match body {
            Some(body) => serde_json::to_vec(body)
                .map_err(|e| HelperClientError::Protocol(format!("encode request: {e}")))?,
            None => Vec::new(),
        };

        let mut stream = UnixStream::connect(&self.socket).map_err(|e| {
            HelperClientError::Unavailable(format!("connect {}: {e}", self.socket.display()))
        })?;
        let io_err =
            |e: std::io::Error| HelperClientError::Unavailable(format!("{method} {path}: {e}"));
        stream.set_read_timeout(Some(timeout)).map_err(io_err)?;
        stream.set_write_timeout(Some(timeout)).map_err(io_err)?;

        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{HELPER_PROTOCOL_HEADER}: {HELPER_PROTOCOL_VERSION}\r\nAccept: application/json\r\n"
        );
        if !body_bytes.is_empty() || method == "POST" {
            head.push_str("Content-Type: application/json\r\n");
            head.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
        }
        head.push_str("Connection: close\r\n\r\n");
        stream.write_all(head.as_bytes()).map_err(io_err)?;
        if !body_bytes.is_empty() {
            stream.write_all(&body_bytes).map_err(io_err)?;
        }
        stream.flush().map_err(io_err)?;

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(io_err)?;
        parse_response::<T>(&raw)
    }
}

fn parse_response<T: serde::de::DeserializeOwned>(
    raw: &[u8],
) -> Result<T, HelperClientError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| HelperClientError::Protocol("response has no header terminator".into()))?;
    let head = std::str::from_utf8(&raw[..split])
        .map_err(|_| HelperClientError::Protocol("response headers are not UTF-8".into()))?;
    let body = &raw[split + 4..];

    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| HelperClientError::Protocol("empty response".into()))?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(HelperClientError::Protocol(format!(
            "unexpected status line: {status_line}"
        )));
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| HelperClientError::Protocol(format!("bad status line: {status_line}")))?;

    let mut protocol_header = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case(HELPER_PROTOCOL_HEADER) {
                protocol_header = Some(value.trim().to_string());
            }
        }
    }
    match protocol_header.as_deref() {
        Some(v) if v == HELPER_PROTOCOL_VERSION.to_string() => {}
        Some(v) => {
            return Err(HelperClientError::Protocol(format!(
                "unsupported helper protocol version: {v}"
            )))
        }
        None => {
            return Err(HelperClientError::Protocol(
                "response is missing the helper protocol header".into(),
            ))
        }
    }

    if (200..300).contains(&status) {
        serde_json::from_slice::<T>(body)
            .map_err(|e| HelperClientError::Protocol(format!("decode response: {e}")))
    } else {
        let text = String::from_utf8_lossy(body).trim().to_string();
        match serde_json::from_slice::<ErrorResponse>(body) {
            Ok(err) => Err(HelperClientError::Rejected {
                code: err.code,
                message: err.error,
            }),
            Err(_) => Err(HelperClientError::Rejected {
                code: format!("http_{status}"),
                message: if text.is_empty() {
                    format!("HTTP {status}")
                } else {
                    text
                },
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{HELPER_PROTOCOL_HEADER, HELPER_PROTOCOL_VERSION};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    /// Minimal one-shot helper server used to exercise the client parser.
    fn spawn_stub_server(
        socket: PathBuf,
        response: Vec<u8>,
    ) -> (std::thread::JoinHandle<()>, std::sync::mpsc::Receiver<String>) {
        let listener = UnixListener::bind(&socket).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_text = String::new();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    request_text.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(rest) = line.trim().strip_prefix("Content-Length:") {
                        content_length = rest.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut body).unwrap();
                }
                request_text.push_str(&String::from_utf8_lossy(&body));
                let mut stream = stream;
                let _ = stream.write_all(&response);
                let _ = stream.flush();
                let _ = tx.send(request_text);
            }
        });
        (handle, rx)
    }

    fn temp_socket(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "flclash-helper-client-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::remove_file(dir.join("helper.sock"));
        dir.join("helper.sock")
    }

    fn ok_response<T: Serialize>(value: &T) -> Vec<u8> {
        let body = serde_json::to_vec(value).unwrap();
        let mut out = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{HELPER_PROTOCOL_HEADER}: {HELPER_PROTOCOL_VERSION}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(&body);
        out
    }

    fn error_response(status: u16, code: &str, message: &str) -> Vec<u8> {
        let body = serde_json::to_vec(&ErrorResponse {
            error: message.to_string(),
            code: code.to_string(),
        })
        .unwrap();
        let mut out = format!(
            "HTTP/1.1 {status} Error\r\nContent-Type: application/json\r\n{HELPER_PROTOCOL_HEADER}: {HELPER_PROTOCOL_VERSION}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn ping_sends_protocol_header_and_parses_response() {
        let socket = temp_socket("ping");
        let expected = PingResponse {
            protocol: HELPER_PROTOCOL_VERSION,
            version: "0.1.0".into(),
            core_sha256: "ab".repeat(32),
            core_path: "/usr/lib/flclash-rs/concord".into(),
        };
        let (handle, rx) = spawn_stub_server(socket.clone(), ok_response(&expected));
        let got = HelperClient::new(&socket)
            .ping(Duration::from_secs(2))
            .unwrap();
        assert_eq!(got, expected);
        let request = rx.recv().unwrap();
        assert!(request.starts_with("GET /ping HTTP/1.1\r\n"), "{request}");
        assert!(request.contains("x-flclash-helper-protocol: 1"), "{request}");
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[test]
    fn start_posts_json_body_and_reads_pid() {
        let socket = temp_socket("start");
        let expected = StartResponse {
            session_id: "cd".repeat(16),
            pid: 4242,
            core_sha256: "ef".repeat(32),
        };
        let (handle, rx) = spawn_stub_server(socket.clone(), ok_response(&expected));
        let request = StartRequest {
            address: "/run/user/1000/flclash-rs-core.sock".into(),
            token: "01".repeat(16),
        };
        let got = HelperClient::new(&socket)
            .start(&request, Duration::from_secs(2))
            .unwrap();
        assert_eq!(got, expected);
        let raw = rx.recv().unwrap();
        assert!(raw.starts_with("POST /start HTTP/1.1\r\n"), "{raw}");
        assert!(raw.contains("Content-Type: application/json"), "{raw}");
        assert!(raw.contains("/run/user/1000/flclash-rs-core.sock"), "{raw}");
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[test]
    fn rejected_response_carries_code_and_message() {
        let socket = temp_socket("reject");
        let (handle, _rx) = spawn_stub_server(
            socket.clone(),
            error_response(409, "core_mismatch", "core SHA-256 mismatch"),
        );
        let err = HelperClient::new(&socket)
            .ping(Duration::from_secs(2))
            .unwrap_err();
        assert_eq!(
            err,
            HelperClientError::Rejected {
                code: "core_mismatch".into(),
                message: "core SHA-256 mismatch".into(),
            }
        );
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[test]
    fn missing_socket_is_unavailable() {
        let socket = temp_socket("missing");
        let err = HelperClient::new(&socket)
            .ping(Duration::from_millis(200))
            .unwrap_err();
        assert!(matches!(err, HelperClientError::Unavailable(_)), "{err}");
    }

    #[test]
    fn wrong_protocol_header_is_reported_as_protocol_error() {
        let socket = temp_socket("wrong-proto");
        let body = serde_json::to_vec(&PingResponse {
            protocol: 99,
            version: "9.9.9".into(),
            core_sha256: String::new(),
            core_path: String::new(),
        })
        .unwrap();
        let mut response = format!(
            "HTTP/1.1 200 OK\r\n{HELPER_PROTOCOL_HEADER}: 99\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(&body);
        let (handle, _rx) = spawn_stub_server(socket.clone(), response);
        let err = HelperClient::new(&socket)
            .ping(Duration::from_secs(2))
            .unwrap_err();
        assert!(matches!(err, HelperClientError::Protocol(_)), "{err}");
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[test]
    fn http_error_without_json_is_rejected() {
        let socket = temp_socket("plain-error");
        let (handle, _rx) = spawn_stub_server(
            socket.clone(),
            b"HTTP/1.1 500 Error\r\nx-flclash-helper-protocol: 1\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom".to_vec(),
        );
        let err = HelperClient::new(&socket)
            .ping(Duration::from_secs(2))
            .unwrap_err();
        assert_eq!(
            err,
            HelperClientError::Rejected {
                code: "http_500".into(),
                message: "boom".into(),
            }
        );
        handle.join().unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }
}
