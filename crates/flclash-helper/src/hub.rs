//! Helper hub: HTTP/1.1-over-Unix-socket server that owns the core sessions.
//!
//! One request per connection. The request line, headers and body are parsed
//! with hard size limits; every request must come from the helper's owner UID
//! (checked with `SO_PEERCRED`), carry `x-flclash-helper-protocol: 1`, name an
//! allowed `Host` and, when it has a body, use `Content-Type: application/json`.
//! Routes: `GET /ping`, `POST /start`, `POST /stop`; anything else is a 404.

use std::fs::Permissions;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::Serialize;

use crate::core::{CoreManager, StartError};
use crate::protocol::{
    validate_address, validate_session_id, validate_token, ErrorResponse, PingResponse,
    StartRequest, StopRequest, StopResponse, CODE_BAD_REQUEST, CODE_CORE_MISMATCH,
    CODE_FORBIDDEN, CODE_NOT_FOUND, CODE_PROTOCOL_MISMATCH, CODE_START_FAILED,
    HELPER_PROTOCOL_HEADER, HELPER_PROTOCOL_VERSION, MAX_BODY_BYTES,
};

/// Upper bound for the request line plus headers.
const MAX_HEAD_BYTES: usize = 8192;
/// How long a single client may stall while sending its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the accept loop sleeps between polls of the shutdown flag.
const ACCEPT_POLL: Duration = Duration::from_millis(25);
/// Socket permissions: any local user may connect, authorization is by peer UID.
const SOCKET_MODE: u32 = 0o666;

/// Set by the SIGTERM/SIGINT handler and checked by the accept loop.
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_stop_signal(_signal: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    // SAFETY: `handle_stop_signal` only stores into an atomic, which is
    // async-signal-safe.
    unsafe {
        let handler = handle_stop_signal as extern "C" fn(libc::c_int);
        libc::signal(libc::SIGTERM, handler as libc::sighandler_t);
        libc::signal(libc::SIGINT, handler as libc::sighandler_t);
    }
}

/// Parsed HTTP request.
#[derive(Debug)]
struct HttpRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn header_values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A request that could not be handled by a route (400/403/404/409/500).
#[derive(Debug)]
struct HttpError {
    status: u16,
    code: &'static str,
    message: String,
}

impl HttpError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, CODE_BAD_REQUEST, message)
    }
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
    /// `(code, message)` for non-2xx responses, used for logging.
    error: Option<(String, String)>,
}

impl HttpResponse {
    fn ok<T: Serialize>(value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => Self {
                status: 200,
                body,
                error: None,
            },
            Err(error) => Self::error(
                500,
                "internal",
                format!("failed to encode response: {error}"),
            ),
        }
    }

    fn error(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        let message = message.into();
        let body = serde_json::to_vec(&ErrorResponse {
            error: message.clone(),
            code: code.to_string(),
        })
        .unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            body,
            error: Some((code.to_string(), message)),
        }
    }

    fn from_error(error: HttpError) -> Self {
        Self::error(error.status, error.code, error.message)
    }
}

/// The helper daemon: owns the managed cores and serves the helper protocol.
pub struct Hub {
    manager: Arc<CoreManager>,
    socket_path: PathBuf,
}

impl Hub {
    /// Creates a hub that will listen on `socket_path` and manage `manager`'s cores.
    pub fn new(manager: Arc<CoreManager>, socket_path: impl Into<PathBuf>) -> Self {
        Self {
            manager,
            socket_path: socket_path.into(),
        }
    }

    /// Path of the Unix socket the hub listens on.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Binds the socket, serves requests until SIGTERM/SIGINT, then stops every
    /// managed core and removes the socket file. Returns the process exit code.
    pub fn run(self) -> i32 {
        STOP_REQUESTED.store(false, Ordering::SeqCst);
        install_signal_handlers();

        let listener = match bind_listener(&self.socket_path) {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("[flclash-rs-helper] {error}");
                return 1;
            }
        };

        let info = self.manager.core_info();
        let sha_prefix: String = self.manager.core_sha256().chars().take(12).collect();
        eprintln!(
            "[flclash-rs-helper] listening on {} as owner {}:{} (core {}, sha256 {sha_prefix}…, euid={})",
            self.socket_path.display(),
            self.manager.owner_uid(),
            self.manager.owner_gid(),
            self.manager.core_path().display(),
            info.euid,
        );

        while !STOP_REQUESTED.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _address)) => {
                    let peer = peer_credentials(&stream);
                    handle_connection(&self, stream, peer);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(ACCEPT_POLL);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    eprintln!("[flclash-rs-helper] accept error: {error}");
                    thread::sleep(ACCEPT_POLL);
                }
            }
            if self.manager.session_count() > 0 {
                self.manager.prune_dead();
            }
        }

        let stopped = self.manager.stop_all();
        let removed = match std::fs::remove_file(&self.socket_path) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => {
                eprintln!(
                    "[flclash-rs-helper] failed to remove socket {}: {error}",
                    self.socket_path.display()
                );
                false
            }
        };
        eprintln!(
            "[flclash-rs-helper] shutting down: stopped {stopped} core session(s), removed socket={removed}"
        );
        0
    }
}

/// Authorizes a peer: only the UID that installed the helper may issue requests.
fn authorize_peer(peer_uid: Option<u32>, owner_uid: u32) -> bool {
    peer_uid == Some(owner_uid)
}

/// Reads `(pid, uid)` of the connecting process with `SO_PEERCRED`.
fn peer_credentials(stream: &UnixStream) -> Option<(u32, u32)> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `ucred` is a plain-old-data struct; zeroing it is valid.
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the pointer and length describe a live, writable `ucred`.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut credentials as *mut libc::ucred as *mut libc::c_void,
            &mut length,
        )
    };
    if result == 0 && length as usize == std::mem::size_of::<libc::ucred>() {
        Some((credentials.pid as u32, credentials.uid))
    } else {
        None
    }
}

/// How long the startup probe waits for an answer from an existing socket.
const PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// Reports whether `socket_path` is held by a live listener that answers or
/// accepts connections. A stale socket file left behind by a crashed helper
/// either refuses the connection or dies without sending anything; a live
/// helper (or any other listener) speaks, or at least keeps the connection
/// open until the probe times out. Treating only the dead cases as stale keeps
/// the startup probe from racing the kernel's teardown of a just-closed
/// listener, which can briefly accept a connection.
fn socket_has_live_peer(socket_path: &Path) -> bool {
    let mut stream = match UnixStream::connect(socket_path) {
        Ok(stream) => stream,
        Err(_) => return false,
    };
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    let request = format!(
        "GET /ping HTTP/1.1\r\nHost: localhost\r\n{HELPER_PROTOCOL_HEADER}: {HELPER_PROTOCOL_VERSION}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut buffer = [0u8; 64];
    match stream.read(&mut buffer) {
        Ok(0) => false,
        Ok(_) => true,
        Err(error)
            if error.kind() == io::ErrorKind::WouldBlock
                || error.kind() == io::ErrorKind::TimedOut =>
        {
            true
        }
        Err(_) => false,
    }
}

/// Binds the helper socket, replacing a stale socket file and refusing to
/// clobber anything that is not a socket or a live helper.
fn bind_listener(socket_path: &Path) -> Result<UnixListener, String> {
    if let Some(parent) = socket_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create socket directory {}: {error}", parent.display()))?;
            let _ = std::fs::set_permissions(parent, Permissions::from_mode(0o755));
        }
    }

    if let Ok(metadata) = std::fs::symlink_metadata(socket_path) {
        if metadata.file_type().is_socket() {
            if socket_has_live_peer(socket_path) {
                return Err(format!(
                    "another helper is already listening on {}",
                    socket_path.display()
                ));
            }
            std::fs::remove_file(socket_path).map_err(|error| {
                format!("cannot remove stale socket {}: {error}", socket_path.display())
            })?;
        } else {
            return Err(format!(
                "refusing to remove non-socket file at {}",
                socket_path.display()
            ));
        }
    }

    let listener = UnixListener::bind(socket_path)
        .map_err(|error| format!("cannot bind {}: {error}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, Permissions::from_mode(SOCKET_MODE))
        .map_err(|error| format!("cannot chmod socket {}: {error}", socket_path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("cannot configure {}: {error}", socket_path.display()))?;
    Ok(listener)
}

fn handle_connection(hub: &Hub, stream: UnixStream, peer: Option<(u32, u32)>) {
    let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
    let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));

    let parsed = {
        let mut reader = BufReader::new(
            (&stream).take((MAX_HEAD_BYTES + MAX_BODY_BYTES) as u64),
        );
        read_request(&mut reader)
    };

    let (response, log_target) = match parsed {
        Ok(request) => {
            let response = handle_request(hub, &request, peer);
            let target = format!("{} {}", request.method, request.target);
            (response, target)
        }
        Err(error) => (HttpResponse::from_error(error), "(malformed request)".to_string()),
    };

    if let Some((code, message)) = &response.error {
        eprintln!(
            "[flclash-rs-helper] request {log_target} -> {} ({code}): {message}",
            response.status
        );
    }
    if let Err(error) = write_response(&mut &stream, response.status, &response.body) {
        eprintln!("[flclash-rs-helper] failed to write response: {error}");
    }
}

fn handle_request(hub: &Hub, request: &HttpRequest, peer: Option<(u32, u32)>) -> HttpResponse {
    let owner_uid = hub.manager.owner_uid();
    let peer_pid = peer.map(|(pid, _)| pid).unwrap_or(0);
    let peer_uid = peer.map(|(_, uid)| uid);

    if !authorize_peer(peer_uid, owner_uid) {
        let message = match peer_uid {
            Some(uid) => format!("peer uid {uid} is not the helper owner (uid {owner_uid})"),
            None => format!("unknown peer uid is not the helper owner (uid {owner_uid})"),
        };
        return HttpResponse::error(
            403,
            CODE_FORBIDDEN,
            message,
        );
    }

    match request.header(HELPER_PROTOCOL_HEADER) {
        Some(version) if version == HELPER_PROTOCOL_VERSION.to_string() => {}
        Some(version) => {
            return HttpResponse::from_error(HttpError::new(
                400,
                CODE_PROTOCOL_MISMATCH,
                format!("unsupported helper protocol version: {version}"),
            ))
        }
        None => {
            return HttpResponse::from_error(HttpError::new(
                400,
                CODE_PROTOCOL_MISMATCH,
                format!("missing {HELPER_PROTOCOL_HEADER} header"),
            ))
        }
    }

    let hosts: Vec<&str> = request.header_values("host").collect();
    if hosts.is_empty() {
        return HttpResponse::from_error(HttpError::bad_request("missing Host header"));
    }
    if !hosts.iter().all(|host| host_allowed(host)) {
        return HttpResponse::from_error(HttpError::bad_request(
            "Host header must be localhost, 127.0.0.1, flclash-rs-helper or [::1]",
        ));
    }

    if request.method == "POST" && !request.body.is_empty() {
        match request.header("content-type") {
            Some(value) if content_type_is_json(value) => {}
            Some(value) => {
                return HttpResponse::from_error(HttpError::bad_request(format!(
                    "Content-Type must be application/json (got {value})"
                )))
            }
            None => {
                return HttpResponse::from_error(HttpError::bad_request(
                    "POST bodies require Content-Type: application/json",
                ))
            }
        }
    }

    match (request.method.as_str(), request.target.as_str()) {
        ("GET", "/ping") => HttpResponse::ok(&PingResponse {
            protocol: HELPER_PROTOCOL_VERSION,
            version: env!("CARGO_PKG_VERSION").to_string(),
            core_sha256: hub.manager.core_sha256().to_string(),
            core_path: hub.manager.core_path().display().to_string(),
        }),
        ("POST", "/start") => handle_start(hub, request, peer_pid),
        ("POST", "/stop") => handle_stop(hub, request),
        (method, target) => HttpResponse::from_error(HttpError::new(
            404,
            CODE_NOT_FOUND,
            format!("route {method} {target} not found"),
        )),
    }
}

fn handle_start(hub: &Hub, request: &HttpRequest, peer_pid: u32) -> HttpResponse {
    let parsed: StartRequest = match serde_json::from_slice(&request.body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return HttpResponse::from_error(HttpError::bad_request(format!(
                "invalid JSON body: {error}"
            )))
        }
    };
    let owner_uid = hub.manager.owner_uid();
    if let Err(message) = validate_address(&parsed.address, owner_uid) {
        return HttpResponse::from_error(HttpError::bad_request(message));
    }
    if let Err(message) = validate_token(&parsed.token) {
        return HttpResponse::from_error(HttpError::bad_request(message));
    }
    let host_pid = if peer_pid == 0 { None } else { Some(peer_pid) };
    match hub.manager.start(&parsed.address, &parsed.token, host_pid) {
        Ok(response) => HttpResponse::ok(&response),
        Err(StartError::InvalidRequest(message)) => {
            HttpResponse::from_error(HttpError::bad_request(message))
        }
        Err(StartError::AlreadyRunning(message)) => {
            HttpResponse::from_error(HttpError::new(409, CODE_START_FAILED, message))
        }
        Err(StartError::CoreMismatch(message)) => {
            HttpResponse::from_error(HttpError::new(409, CODE_CORE_MISMATCH, message))
        }
        Err(StartError::CoreMissing(message)) | Err(StartError::Spawn(message)) => {
            HttpResponse::from_error(HttpError::new(500, CODE_START_FAILED, message))
        }
    }
}

fn handle_stop(hub: &Hub, request: &HttpRequest) -> HttpResponse {
    let parsed: StopRequest = match serde_json::from_slice(&request.body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return HttpResponse::from_error(HttpError::bad_request(format!(
                "invalid JSON body: {error}"
            )))
        }
    };
    if let Err(message) = validate_session_id(&parsed.session_id) {
        return HttpResponse::from_error(HttpError::bad_request(message));
    }
    let stopped = hub.manager.stop(&parsed.session_id);
    HttpResponse::ok(&StopResponse {
        session_id: parsed.session_id,
        stopped,
    })
}

/// `Host` allow-list: localhost, loopback addresses, and the helper's own name,
/// with an optional numeric port suffix (`[::1]` may be followed by `:port`).
fn host_allowed(value: &str) -> bool {
    let lowercase = value.trim().to_ascii_lowercase();
    let value = lowercase.as_str();
    let host = if let Some(rest) = value.strip_prefix('[') {
        match rest.find(']') {
            Some(index) => &value[..index + 2],
            None => return false,
        }
    } else if let Some((name, port)) = value.rsplit_once(':') {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            name
        } else {
            return false;
        }
    } else {
        value
    };
    matches!(
        host,
        "localhost" | "127.0.0.1" | "flclash-rs-helper" | "[::1]"
    )
}

fn content_type_is_json(value: &str) -> bool {
    value
        .split(';')
        .next()
        .map(|media_type| media_type.trim().eq_ignore_ascii_case("application/json"))
        .unwrap_or(false)
}

fn read_request<R: BufRead>(reader: &mut R) -> Result<HttpRequest, HttpError> {
    let mut head_bytes = 0usize;
    let mut request_line: Option<String> = None;
    let mut headers: Vec<(String, String)> = Vec::new();

    loop {
        let mut raw = Vec::new();
        let read = reader.read_until(b'\n', &mut raw).map_err(|error| {
            HttpError::bad_request(format!("failed to read request: {error}"))
        })?;
        if read == 0 {
            return if head_bytes == 0 {
                Err(HttpError::bad_request("empty request"))
            } else {
                Err(HttpError::bad_request("incomplete request headers"))
            };
        }
        if raw.last() != Some(&b'\n') {
            return Err(HttpError::bad_request(format!(
                "request line or header exceeds {MAX_HEAD_BYTES} bytes"
            )));
        }
        head_bytes += read;
        if head_bytes > MAX_HEAD_BYTES {
            return Err(HttpError::bad_request(format!(
                "request headers exceed {MAX_HEAD_BYTES} bytes"
            )));
        }
        let mut line = &raw[..raw.len() - 1];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        let line = std::str::from_utf8(line)
            .map_err(|_| HttpError::bad_request("request head is not valid UTF-8"))?;
        if line.is_empty() {
            break;
        }
        if request_line.is_none() {
            request_line = Some(line.to_string());
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpError::bad_request(format!(
                "malformed header line: {line}"
            )));
        };
        let name = name.trim();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(HttpError::bad_request(format!(
                "invalid header name: {name}"
            )));
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }

    let Some(request_line) = request_line else {
        return Err(HttpError::bad_request("missing request line"));
    };
    let parts: Vec<&str> = request_line.split(' ').collect();
    if parts.len() != 3 || parts.iter().any(|part| part.is_empty()) {
        return Err(HttpError::bad_request(format!(
            "malformed request line: {request_line}"
        )));
    }
    let (method, target, version) = (parts[0], parts[1], parts[2]);
    if version != "HTTP/1.1" {
        return Err(HttpError::bad_request(format!(
            "unsupported HTTP version: {version}"
        )));
    }
    if !target.starts_with('/') {
        return Err(HttpError::bad_request(format!(
            "request target must start with '/': {target}"
        )));
    }
    if !method
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b == b'-' || b == b'_')
    {
        return Err(HttpError::bad_request(format!(
            "invalid request method: {method}"
        )));
    }

    if headers.iter().any(|(name, _)| name == "transfer-encoding") {
        return Err(HttpError::bad_request(
            "Transfer-Encoding is not supported; send Content-Length",
        ));
    }
    let mut content_length: Option<usize> = None;
    for (_, value) in headers.iter().filter(|(name, _)| name == "content-length") {
        if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
            return Err(HttpError::bad_request(format!(
                "invalid Content-Length: {value}"
            )));
        }
        let length: usize = value
            .parse()
            .map_err(|_| HttpError::bad_request(format!("invalid Content-Length: {value}")))?;
        if length > MAX_BODY_BYTES {
            return Err(HttpError::bad_request(format!(
                "request body exceeds {MAX_BODY_BYTES} bytes"
            )));
        }
        if let Some(previous) = content_length {
            if previous != length {
                return Err(HttpError::bad_request(
                    "conflicting Content-Length headers",
                ));
            }
        }
        content_length = Some(length);
    }
    let length = content_length.unwrap_or(0);
    let mut body = vec![0u8; length];
    if length > 0 {
        reader
            .read_exact(&mut body)
            .map_err(|error| HttpError::bad_request(format!("incomplete request body: {error}")))?;
    }

    Ok(HttpRequest {
        method: method.to_string(),
        target: target.to_string(),
        headers,
        body,
    })
}

fn write_response<W: Write>(writer: &mut W, status: u16, body: &[u8]) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{HELPER_PROTOCOL_HEADER}: {HELPER_PROTOCOL_VERSION}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    writer.write_all(head.as_bytes())?;
    writer.write_all(body)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{HelperClient, HelperClientError};
    use crate::core::CoreInfo;
    use std::os::unix::net::UnixListener;
    use std::sync::Mutex;
    use tempfile::TempDir;

    /// Hub tests share process-global state (the shutdown flag and the signal
    /// handlers), so they run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn current_ids() -> (u32, u32) {
        unsafe { (libc::geteuid(), libc::getegid()) }
    }

    fn address_for(uid: u32, tag: &str) -> String {
        format!(
            "/run/user/{uid}/flclash-rs-core-{tag}-{}-{}.sock",
            std::process::id(),
            crate::core::generate_session_id()
        )
    }

    const STUB_CORE: &str = "#!/bin/sh\nIFS= read -r token\nprintf '%s\\n' \"$1\" > \"$0.argv\"\nprintf '%s\\n' \"$token\" > \"$0.token\"\nexec sleep 30\n";

    fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if condition() {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    struct Harness {
        dir: TempDir,
        socket: PathBuf,
        manager: Arc<CoreManager>,
        thread: Option<thread::JoinHandle<i32>>,
    }

    impl Harness {
        fn start() -> Self {
            let (uid, gid) = current_ids();
            Self::start_with(uid, gid, true, STUB_CORE)
        }

        fn start_with(owner_uid: u32, owner_gid: u32, pinned: bool, core_body: &str) -> Self {
            let dir = TempDir::new().expect("tempdir");
            let core = dir.path().join("concord");
            std::fs::write(&core, core_body).expect("write stub core");
            std::fs::set_permissions(&core, Permissions::from_mode(0o755)).expect("chmod stub core");
            let sha = crate::core::sha256_file(&core).expect("hash stub core");
            let euid = unsafe { libc::geteuid() };
            let manager = Arc::new(CoreManager::new(CoreInfo {
                path: core.clone(),
                sha256: sha,
                owner_uid,
                owner_gid,
                euid,
                pinned,
            }));
            let socket = dir.path().join("helper.sock");
            let hub = Hub::new(Arc::clone(&manager), socket.clone());
            let thread_socket = socket.clone();
            let thread = thread::spawn(move || hub.run());
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !thread_socket.exists() {
                if std::time::Instant::now() >= deadline {
                    panic!("helper hub did not create its socket in time");
                }
                thread::sleep(Duration::from_millis(10));
            }
            Self {
                dir,
                socket,
                manager,
                thread: Some(thread),
            }
        }

        fn core_path(&self) -> PathBuf {
            self.dir.path().join("concord")
        }

        fn client(&self) -> HelperClient {
            HelperClient::new(&self.socket)
        }

        fn shutdown(mut self) -> i32 {
            STOP_REQUESTED.store(true, Ordering::SeqCst);
            match self.thread.take() {
                Some(thread) => thread.join().expect("hub thread panicked"),
                None => 0,
            }
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            if let Some(thread) = self.thread.take() {
                STOP_REQUESTED.store(true, Ordering::SeqCst);
                let _ = thread.join();
            }
        }
    }

    struct RawResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl RawResponse {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }

        fn json(&self) -> serde_json::Value {
            serde_json::from_str(&self.body).expect("response body is JSON")
        }
    }

    fn parse_raw(raw: &[u8]) -> RawResponse {
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("response has header terminator");
        let head = std::str::from_utf8(&raw[..split]).expect("response head is UTF-8");
        let body = String::from_utf8_lossy(&raw[split + 4..]).into_owned();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().expect("status line");
        let mut parts = status_line.split_whitespace();
        assert_eq!(parts.next(), Some("HTTP/1.1"), "status line: {status_line}");
        let status: u16 = parts.next().expect("status code").parse().expect("numeric status");
        let mut headers = Vec::new();
        for line in lines {
            let (name, value) = line.split_once(':').expect("header line");
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
        RawResponse {
            status,
            headers,
            body,
        }
    }

    fn raw_request(socket: &Path, request: &[u8]) -> RawResponse {
        let mut stream = UnixStream::connect(socket).expect("connect to hub");
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .expect("set read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(4)))
            .expect("set write timeout");
        stream.write_all(request).expect("write request");
        stream.flush().expect("flush request");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read response");
        parse_raw(&raw)
    }

    fn valid_post(target: &str, body: &str) -> Vec<u8> {
        format!(
            "POST {target} HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    fn valid_get(target: &str) -> Vec<u8> {
        format!(
            "GET {target} HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn authorize_peer_requires_exact_owner_uid() {
        assert!(authorize_peer(Some(1000), 1000));
        assert!(!authorize_peer(Some(1000), 1001));
        assert!(!authorize_peer(Some(0), 1000));
        assert!(!authorize_peer(None, 1000));
    }

    #[test]
    fn host_validation_accepts_loopback_names_and_ports() {
        for host in [
            "localhost",
            "LOCALHOST",
            "localhost:7890",
            "127.0.0.1",
            "127.0.0.1:8080",
            "flclash-rs-helper",
            "flclash-rs-helper:80",
            "[::1]",
            "[::1]:8080",
        ] {
            assert!(host_allowed(host), "{host} should be allowed");
        }
        for host in [
            "evil.example",
            "example.com",
            "192.168.1.5",
            "localhost.evil.example",
            "::1",
            "[::1",
            "localhost:notaport",
            "",
        ] {
            assert!(!host_allowed(host), "{host} should be rejected");
        }
    }

    #[test]
    fn content_type_validation_accepts_json_with_parameters() {
        assert!(content_type_is_json("application/json"));
        assert!(content_type_is_json("Application/JSON; charset=utf-8"));
        assert!(!content_type_is_json("text/plain"));
        assert!(!content_type_is_json("application/jsonx"));
        assert!(!content_type_is_json(""));
    }

    #[test]
    fn ping_reports_protocol_version_core_hash_and_identity() {
        let _guard = lock();
        let harness = Harness::start();
        let client = harness.client();
        let ping = client.ping(Duration::from_secs(3)).expect("ping");
        assert_eq!(ping.protocol, HELPER_PROTOCOL_VERSION);
        assert_eq!(ping.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            ping.core_sha256,
            crate::core::sha256_file(&harness.core_path()).expect("hash core")
        );
        assert_eq!(ping.core_path, harness.core_path().display().to_string());

        // Raw response shape: HTTP/1.1, JSON content type, protocol header, length, close.
        let raw = raw_request(&harness.socket, &valid_get("/ping"));
        assert_eq!(raw.status, 200);
        assert_eq!(raw.header("content-type"), Some("application/json"));
        assert_eq!(
            raw.header("x-flclash-helper-protocol"),
            Some(HELPER_PROTOCOL_VERSION.to_string().as_str())
        );
        assert_eq!(raw.header("connection"), Some("close"));
        let length: usize = raw
            .header("content-length")
            .expect("content-length")
            .parse()
            .expect("numeric content-length");
        assert_eq!(length, raw.body.len());
        assert_eq!(raw.json()["protocol"], 1);
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn start_and_stop_roundtrip_delivers_address_and_token() {
        let _guard = lock();
        let harness = Harness::start();
        let (uid, _) = current_ids();
        let client = harness.client();
        let address = address_for(uid, "roundtrip");
        let token = "0123456789abcdef0123456789abcdef".to_string();
        let started = client
            .start(
                &StartRequest {
                    address: address.clone(),
                    token: token.clone(),
                },
                Duration::from_secs(5),
            )
            .expect("start");
        assert_eq!(started.session_id.len(), 32);
        assert!(validate_session_id(&started.session_id).is_ok());
        assert!(started.pid > 0);
        assert!(crate::core::pid_alive(started.pid));
        assert_eq!(started.core_sha256, harness.manager.core_sha256());
        assert_eq!(harness.manager.session_count(), 1);

        let argv_file = harness.core_path().with_extension("argv");
        let token_file = harness.core_path().with_extension("token");
        assert!(wait_until(Duration::from_secs(3), || {
            argv_file.exists() && token_file.exists()
        }));
        assert_eq!(
            std::fs::read_to_string(&argv_file).expect("argv file").trim(),
            address
        );
        assert_eq!(
            std::fs::read_to_string(&token_file).expect("token file").trim(),
            token
        );

        let stop = client
            .stop(
                &StopRequest {
                    session_id: started.session_id.clone(),
                },
                Duration::from_secs(5),
            )
            .expect("stop");
        assert_eq!(stop.session_id, started.session_id);
        assert!(stop.stopped);
        assert!(!crate::core::pid_alive(started.pid));
        assert_eq!(harness.manager.session_count(), 0);

        // Stopping again (unknown/already stopped session) is idempotent.
        let again = client
            .stop(
                &StopRequest {
                    session_id: started.session_id.clone(),
                },
                Duration::from_secs(5),
            )
            .expect("stop again");
        assert!(!again.stopped);

        let unknown = client
            .stop(
                &StopRequest {
                    session_id: "0".repeat(32),
                },
                Duration::from_secs(5),
            )
            .expect("stop unknown");
        assert!(!unknown.stopped);
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn duplicate_address_is_rejected_while_a_second_address_starts() {
        let _guard = lock();
        let harness = Harness::start();
        let (uid, _) = current_ids();
        let client = harness.client();
        let first_address = address_for(uid, "dup");
        let first = client
            .start(
                &StartRequest {
                    address: first_address.clone(),
                    token: "11".repeat(16),
                },
                Duration::from_secs(5),
            )
            .expect("first start");

        let duplicate = client
            .start(
                &StartRequest {
                    address: first_address,
                    token: "22".repeat(16),
                },
                Duration::from_secs(5),
            )
            .expect_err("duplicate address must fail");
        match duplicate {
            HelperClientError::Rejected { code, message } => {
                assert_eq!(code, "start_failed");
                assert!(message.contains("already running"), "{message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let second = client
            .start(
                &StartRequest {
                    address: address_for(uid, "dup-second"),
                    token: "33".repeat(16),
                },
                Duration::from_secs(5),
            )
            .expect("second address should start");
        assert_ne!(first.session_id, second.session_id);
        assert_ne!(first.pid, second.pid);
        assert_eq!(harness.manager.session_count(), 2);

        assert!(
            client
                .stop(
                    &StopRequest {
                        session_id: first.session_id
                    },
                    Duration::from_secs(5),
                )
                .expect("stop first")
                .stopped
        );
        assert!(
            client
                .stop(
                    &StopRequest {
                        session_id: second.session_id
                    },
                    Duration::from_secs(5),
                )
                .expect("stop second")
                .stopped
        );
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn invalid_start_requests_return_400_bad_request() {
        let _guard = lock();
        let harness = Harness::start();
        let (uid, _) = current_ids();
        let client = harness.client();
        let cases = [
            // Address outside the owner's runtime directory.
            ("/tmp/flclash-rs-core.sock".to_string(), "44".repeat(16)),
            (
                format!("/run/user/{}/other.sock", uid + 1),
                "44".repeat(16),
            ),
            (address_for(uid, "bad-token"), "NOT-HEX".to_string()),
            (address_for(uid, "short-token"), "44".repeat(15)),
        ];
        for (address, token) in cases {
            let error = client
                .start(&StartRequest { address, token }, Duration::from_secs(3))
                .expect_err("invalid start must be rejected");
            match error {
                HelperClientError::Rejected { code, .. } => assert_eq!(code, "bad_request"),
                other => panic!("unexpected error: {other:?}"),
            }
        }

        // Malformed JSON and wrong field types are also bad_request.
        for body in [
            "not json",
            "{}",
            r#"{"address": 1, "token": "44"}"#,
            r#"{"address":"/run/user/1000/flclash-rs-core.sock"}"#,
        ] {
            let raw = raw_request(&harness.socket, &valid_post("/start", body));
            assert_eq!(raw.status, 400, "body {body}");
            assert_eq!(raw.json()["code"], "bad_request", "body {body}");
        }

        // Invalid stop session ids are bad_request too.
        let raw = raw_request(&harness.socket, &valid_post("/stop", r#"{"session_id":"nope"}"#));
        assert_eq!(raw.status, 400);
        assert_eq!(raw.json()["code"], "bad_request");
        assert_eq!(harness.manager.session_count(), 0);
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn protocol_header_mismatch_returns_400_protocol_mismatch() {
        let _guard = lock();
        let harness = Harness::start();

        let missing = raw_request(
            &harness.socket,
            b"GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(missing.status, 400);
        assert_eq!(missing.json()["code"], "protocol_mismatch");

        let wrong = raw_request(
            &harness.socket,
            b"GET /ping HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 2\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(wrong.status, 400);
        assert_eq!(wrong.json()["code"], "protocol_mismatch");

        // The client surfaces it as a typed rejection, not a transport error.
        let error = raw_request(
            &harness.socket,
            b"GET /ping HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 9\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(error.header("x-flclash-helper-protocol"), Some("1"));
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn non_owner_peer_is_forbidden_before_processing() {
        let _guard = lock();
        let harness = Harness::start_with(9999, 9999, true, STUB_CORE);
        let client = harness.client();
        let error = client
            .ping(Duration::from_secs(3))
            .expect_err("foreign peer must be forbidden");
        match error {
            HelperClientError::Rejected { code, message } => {
                assert_eq!(code, "forbidden");
                assert!(message.contains("9999"), "{message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }

        // Even a valid start request is rejected before the manager is touched.
        let raw = raw_request(
            &harness.socket,
            &valid_post(
                "/start",
                &format!(
                    r#"{{"address":"{}","token":"{}"}}"#,
                    address_for(9999, "forbidden"),
                    "55".repeat(16)
                ),
            ),
        );
        assert_eq!(raw.status, 403);
        assert_eq!(raw.json()["code"], "forbidden");
        assert_eq!(harness.manager.session_count(), 0);
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn host_and_content_type_headers_are_validated() {
        let _guard = lock();
        let harness = Harness::start();
        let stop_body = format!(r#"{{"session_id":"{}"}}"#, "0".repeat(32));

        // Allowed Host variants.
        for host in ["localhost", "127.0.0.1:7890", "flclash-rs-helper", "[::1]:80"] {
            let request = format!(
                "GET /ping HTTP/1.1\r\nHost: {host}\r\nx-flclash-helper-protocol: 1\r\nConnection: close\r\n\r\n"
            );
            let raw = raw_request(&harness.socket, request.as_bytes());
            assert_eq!(raw.status, 200, "Host: {host}");
        }

        // Missing Host and foreign Host are bad_request.
        let missing_host = raw_request(
            &harness.socket,
            b"GET /ping HTTP/1.1\r\nx-flclash-helper-protocol: 1\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(missing_host.status, 400);
        assert_eq!(missing_host.json()["code"], "bad_request");
        let bad_host = raw_request(
            &harness.socket,
            b"GET /ping HTTP/1.1\r\nHost: evil.example\r\nx-flclash-helper-protocol: 1\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(bad_host.status, 400);
        assert_eq!(bad_host.json()["code"], "bad_request");

        // Content-Type is required for POST bodies and must be JSON.
        let wrong_type = format!(
            "POST /stop HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{stop_body}",
            stop_body.len()
        );
        let raw = raw_request(&harness.socket, wrong_type.as_bytes());
        assert_eq!(raw.status, 400);
        assert_eq!(raw.json()["code"], "bad_request");

        let no_type = format!(
            "POST /stop HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{stop_body}",
            stop_body.len()
        );
        let raw = raw_request(&harness.socket, no_type.as_bytes());
        assert_eq!(raw.status, 400);
        assert_eq!(raw.json()["code"], "bad_request");

        // JSON with a charset parameter is accepted.
        let with_charset = format!(
            "POST /stop HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{stop_body}",
            stop_body.len()
        );
        let raw = raw_request(&harness.socket, with_charset.as_bytes());
        assert_eq!(raw.status, 200);
        assert_eq!(raw.json()["stopped"], false);
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn unknown_routes_and_methods_return_404_not_found() {
        let _guard = lock();
        let harness = Harness::start();
        for (method, target) in [
            ("GET", "/nope"),
            ("POST", "/ping"),
            ("GET", "/start"),
            ("POST", "/install"),
            ("DELETE", "/stop"),
            ("GET", "/"),
        ] {
            let request = format!(
                "{method} {target} HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n"
            );
            let raw = raw_request(&harness.socket, request.as_bytes());
            assert_eq!(raw.status, 404, "{method} {target}");
            assert_eq!(raw.json()["code"], "not_found", "{method} {target}");
            assert_eq!(raw.header("x-flclash-helper-protocol"), Some("1"));
        }
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn malformed_http_requests_return_400_bad_request() {
        let _guard = lock();
        let harness = Harness::start();

        let cases: Vec<Vec<u8>> = vec![
            b"garbage\r\n\r\n".to_vec(),
            b"GET /ping HTTP/1.0\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\n\r\n".to_vec(),
            b"GET /ping HTTP/1.1\r\nBrokenHeader\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\n\r\n".to_vec(),
            b"GET /ping HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
            b"POST /start HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Type: application/json\r\nContent-Length: 5000\r\n\r\n".to_vec(),
            b"POST /start HTTP/1.1\r\nHost: localhost\r\nx-flclash-helper-protocol: 1\r\nContent-Type: application/json\r\nContent-Length: abc\r\n\r\n".to_vec(),
        ];
        for request in cases {
            let raw = raw_request(&harness.socket, &request);
            assert_eq!(
                raw.status,
                400,
                "request: {:?}",
                String::from_utf8_lossy(&request)
            );
            assert_eq!(raw.json()["code"], "bad_request");
            assert_eq!(raw.header("x-flclash-helper-protocol"), Some("1"));
        }

        // A connection closed without a request is rejected without hanging.
        let mut stream = UnixStream::connect(&harness.socket).expect("connect");
        stream
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown write half");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read response");
        assert_eq!(parse_raw(&raw).status, 400);

        // An oversized header block is rejected.
        let mut stream = UnixStream::connect(&harness.socket).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .expect("timeout");
        let mut request = b"GET /ping HTTP/1.1\r\nX-Pad: ".to_vec();
        request.extend(std::iter::repeat_n(b'A', 9000));
        stream.write_all(&request).expect("write oversized head");
        stream
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown write half");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read response");
        assert_eq!(parse_raw(&raw).status, 400);
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn pinned_core_that_changes_on_disk_returns_409_core_mismatch() {
        let _guard = lock();
        let harness = Harness::start();
        let (uid, _) = current_ids();
        let client = harness.client();
        let first = client
            .start(
                &StartRequest {
                    address: address_for(uid, "pinned-first"),
                    token: "66".repeat(16),
                },
                Duration::from_secs(5),
            )
            .expect("first start with matching pinned hash");

        // Replace the core on disk: the pinned hash no longer matches.
        std::fs::write(
            harness.core_path(),
            "#!/bin/sh\nIFS= read -r token\nexec sleep 31\n",
        )
        .expect("overwrite core");
        std::fs::set_permissions(&harness.core_path(), Permissions::from_mode(0o755))
            .expect("chmod core");

        let error = client
            .start(
                &StartRequest {
                    address: address_for(uid, "pinned-second"),
                    token: "77".repeat(16),
                },
                Duration::from_secs(5),
            )
            .expect_err("changed core must be rejected");
        match error {
            HelperClientError::Rejected { code, message } => {
                assert_eq!(code, "core_mismatch");
                assert!(message.contains("changed on disk"), "{message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(harness.manager.session_count(), 1);

        assert!(
            client
                .stop(
                    &StopRequest {
                        session_id: first.session_id
                    },
                    Duration::from_secs(5),
                )
                .expect("stop first")
                .stopped
        );
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn shutdown_stops_running_cores_and_removes_the_socket() {
        let _guard = lock();
        let harness = Harness::start();
        let socket = harness.socket.clone();
        let manager = Arc::clone(&harness.manager);
        let (uid, _) = current_ids();
        let started = harness
            .client()
            .start(
                &StartRequest {
                    address: address_for(uid, "shutdown"),
                    token: "88".repeat(16),
                },
                Duration::from_secs(5),
            )
            .expect("start");
        assert!(crate::core::pid_alive(started.pid));
        assert!(socket.exists());

        let code = harness.shutdown();
        assert_eq!(code, 0);
        assert!(!socket.exists(), "socket must be removed on shutdown");
        assert_eq!(manager.session_count(), 0);
        assert!(
            wait_until(Duration::from_secs(2), || !crate::core::pid_alive(started.pid)),
            "managed core must be stopped on shutdown"
        );
        assert!(UnixStream::connect(&socket).is_err());
    }

    #[test]
    fn second_hub_on_the_same_socket_is_refused() {
        let _guard = lock();
        let harness = Harness::start();
        let second = Hub::new(Arc::clone(&harness.manager), harness.socket.clone());
        assert_eq!(second.run(), 1, "second helper must fail to bind");
        // The first hub keeps serving.
        let ping = harness.client().ping(Duration::from_secs(3)).expect("ping");
        assert_eq!(ping.protocol, 1);
        assert_eq!(harness.shutdown(), 0);
    }

    #[test]
    fn stale_sockets_are_replaced_and_non_sockets_are_never_removed() {
        let dir = TempDir::new().expect("tempdir");
        let socket_path = dir.path().join("helper.sock");

        // A listening socket is a live helper: refuse to bind.
        let live = UnixListener::bind(&socket_path).expect("bind live listener");
        let error = bind_listener(&socket_path).expect_err("live socket must be refused");
        assert!(error.contains("already listening"), "{error}");
        drop(live);

        // The dead listener left the socket file behind: it is stale and replaced.
        assert!(socket_path.exists());
        let listener = bind_listener(&socket_path).expect("stale socket must be replaced");
        let metadata = std::fs::symlink_metadata(&socket_path).expect("stat socket");
        assert!(metadata.file_type().is_socket());
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o666,
            "socket must be world-connectable"
        );
        drop(listener);
        std::fs::remove_file(&socket_path).expect("cleanup socket");

        // A regular file at the socket path is never removed.
        std::fs::write(&socket_path, b"not a socket").expect("write regular file");
        let error = bind_listener(&socket_path).expect_err("non-socket must be refused");
        assert!(error.contains("non-socket"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&socket_path).expect("file intact"),
            "not a socket"
        );
    }
}
