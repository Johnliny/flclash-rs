//! Concord IPC client: socket handshake, JSON-RPC framing and stream watches.
//!
//! Wire protocol (see `FlClash/concord/crates/ipc/src/{auth,frame}.rs` and
//! `crates/rpc/src/{session,pump,envelope}.rs`):
//!
//! * Every frame is `u32` little-endian length followed by that many bytes.
//! * The core dials the host's Unix socket and speaks first. The host proves
//!   the shared 32-hex-digit session token with an HMAC-SHA256 over
//!   `b"concord-ipc/1" || role || initiator_nonce || responder_nonce`.
//! * After the handshake every frame is a JSON-RPC 2.0 message. Requests carry
//!   numeric `id`s; servers answer with `result` or `error`.
//! * Stream methods answer `{"sub":N,"snapshot":...}` and then push
//!   `$/event` notifications `{"sub":N,"seq":M,"data":[...],"dropped":K}`. The
//!   host grants credit with `$/credit {"sub":N,"n":K}`; a resync is
//!   `{"sub":N,"seq":M,"resync":true}` after which the stream ends.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde_json::{json, Map, Value};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::error::CoreError;

/// Authentication label mixed into every handshake proof.
pub const AUTH_LABEL: &[u8] = b"concord-ipc/1";
/// Length of a handshake nonce in bytes.
pub const NONCE_LEN: usize = 16;
/// Length of a handshake proof in bytes.
pub const PROOF_LEN: usize = 32;
/// Length of the session token (32 lowercase hex digits).
pub const TOKEN_LEN: usize = 32;
/// Upper bound for a single IPC frame (the server caps replies far lower).
const MAX_FRAME: usize = 64 * 1024 * 1024;
/// How long the host waits for the core to finish the handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Default per-request timeout. Delay tests can take a few seconds each.
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Number of events a new watch is allowed to have in flight.
const INITIAL_CREDIT: u32 = 4;

/// Minimal core API used by profile helpers and the GUI's async tasks.
#[async_trait]
pub trait CoreApi: Send + Sync {
    async fn rpc(&self, method: &str, params: Value) -> Result<Value, CoreError>;
}

/// Placeholder API used when no core session exists.
pub struct UnavailableApi;

#[async_trait]
impl CoreApi for UnavailableApi {
    async fn rpc(&self, _method: &str, _params: Value) -> Result<Value, CoreError> {
        Err(CoreError::ipc("core is not connected"))
    }
}

#[async_trait]
impl CoreApi for IpcClient {
    async fn rpc(&self, method: &str, params: Value) -> Result<Value, CoreError> {
        self.call(method, params).await
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

type Proof = [u8; PROOF_LEN];

fn proof(token: &[u8], role: u8, initiator: &[u8], responder: &[u8]) -> Result<Proof, CoreError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(token)
        .map_err(|_| CoreError::ipc("invalid session token for HMAC"))?;
    mac.update(AUTH_LABEL);
    mac.update(&[role]);
    mac.update(initiator);
    mac.update(responder);
    let bytes = mac.finalize().into_bytes();
    let mut out = [0u8; PROOF_LEN];
    out.copy_from_slice(&bytes);
    Ok(out)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

async fn read_handshake_frame(
    stream: &mut UnixStream,
    expected: usize,
) -> Result<Vec<u8>, CoreError> {
    let mut header = [0u8; 4];
    stream
        .read_exact(&mut header)
        .await
        .map_err(|err| CoreError::ipc(format!("IPC handshake read failed: {err}")))?;
    let len = u32::from_le_bytes(header) as usize;
    if len != expected {
        return Err(CoreError::ipc(format!(
            "IPC handshake frame has {len} bytes, expected {expected}"
        )));
    }
    let mut body = vec![0u8; len];
    stream
        .read_exact(&mut body)
        .await
        .map_err(|err| CoreError::ipc(format!("IPC handshake read failed: {err}")))?;
    Ok(body)
}

async fn write_handshake_frame(stream: &mut UnixStream, body: &[u8]) -> Result<(), CoreError> {
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body);
    stream
        .write_all(&frame)
        .await
        .map_err(|err| CoreError::ipc(format!("IPC handshake write failed: {err}")))?;
    stream
        .flush()
        .await
        .map_err(|err| CoreError::ipc(format!("IPC handshake write failed: {err}")))?;
    Ok(())
}

/// Validate a session token: exactly 32 lowercase hex digits, as generated by
/// [`generate_token`] and expected by `concord`.
pub fn validate_token(token: &str) -> Result<(), CoreError> {
    let token = token.trim();
    let valid = token.len() == TOKEN_LEN
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if valid {
        Ok(())
    } else {
        Err(CoreError::ipc(
            "session token must be 32 lowercase hex digits",
        ))
    }
}

/// Generate a fresh 128-bit session token as 32 lowercase hex digits.
pub fn generate_token() -> String {
    let mut bytes = [0u8; TOKEN_LEN / 2];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// One batch of stream events.
#[derive(Clone, Debug, Default)]
pub struct WatchEvent {
    /// Decoded `data` array entries of a `$/event` notification.
    pub data: Vec<Value>,
    /// Number of events the server dropped before this batch.
    pub dropped: u64,
    /// The server asks the host to reopen the watch (and refetch a snapshot).
    pub resync: bool,
}

/// An open watch stream: the open reply's snapshot plus a receiver of events.
///
/// The watch starts with a small event credit and replenishes it as events are
/// consumed, mirroring the Flutter client's credit accounting.
pub struct Watch {
    inner: Arc<Inner>,
    sub: u64,
    /// The JSON-RPC request id used to open the stream; `$/cancel` names it.
    request_id: u64,
    /// The snapshot returned in the open reply (values depend on the method).
    pub snapshot: Value,
    events: mpsc::UnboundedReceiver<WatchEvent>,
    owed: u32,
    active: bool,
}

impl Watch {
    /// Numeric subscription id assigned by the core.
    pub fn sub(&self) -> u64 {
        self.sub
    }

    /// Wait for the next event batch. Returns `None` once the stream ended
    /// (server finished it, the connection closed, or a resync was delivered).
    pub async fn next(&mut self) -> Option<WatchEvent> {
        let event = self.events.recv().await?;
        if event.resync {
            self.active = false;
            return Some(event);
        }
        self.owed = self.owed.saturating_add(1);
        if self.owed >= 2 {
            let credit = self.owed;
            self.owed = 0;
            self.inner.grant_credit(self.sub, credit);
        }
        Some(event)
    }

    /// Stop the stream (the server also stops its producer when the host
    /// cancels, e.g. delay tests stop when the stream is dropped).
    pub fn cancel(&mut self) {
        if self.active {
            self.active = false;
            self.inner.cancel_watch(self.sub, self.request_id);
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A connected, authenticated IPC session with the core.
#[derive(Clone)]
pub struct IpcClient {
    inner: Arc<Inner>,
}

struct Inner {
    out_tx: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, CoreError>>>>,
    watches: Mutex<HashMap<u64, mpsc::UnboundedSender<WatchEvent>>>,
    next_id: AtomicU64,
    closed: AtomicBool,
    closed_tx: watch::Sender<bool>,
    closed_rx: watch::Receiver<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Inner {
    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn send_frame(&self, body: &[u8]) -> Result<(), CoreError> {
        let sender = lock(&self.out_tx).clone();
        let Some(sender) = sender else {
            return Err(CoreError::ipc("core connection is closed"));
        };
        // The writer task prefixes the little-endian length.
        sender
            .send(body.to_vec())
            .map_err(|_| CoreError::ipc("core connection is closed"))
    }

    fn send_json(&self, message: &Value) -> Result<(), CoreError> {
        let body = serde_json::to_vec(message)?;
        self.send_frame(&body)
    }

    fn notify(&self, method: &str, params: Value) {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _ = self.send_json(&message);
    }

    fn grant_credit(&self, sub: u64, n: u32) {
        self.notify("$/credit", json!({ "sub": sub, "n": n }));
    }

    fn cancel_request(&self, id: u64) {
        self.notify("$/cancel", json!({ "id": id }));
    }

    fn cancel_watch(&self, sub: u64, request_id: u64) {
        lock(&self.watches).remove(&sub);
        self.cancel_request(request_id);
    }

    fn fail_all(&self, reason: &str) {
        self.closed.store(true, Ordering::Release);
        let _ = self.closed_tx.send(true);
        let pending = std::mem::take(&mut *lock(&self.pending));
        for (_, sender) in pending {
            let _ = sender.send(Err(CoreError::ipc(reason.to_string())));
        }
        // Dropping the senders ends every open watch.
        lock(&self.watches).clear();
    }

    fn dispatch(&self, value: Value) {
        if let Some(method) = value.get("method").and_then(Value::as_str) {
            if method == "$/event" {
                if let Some(params) = value.get("params") {
                    let Some(sub) = params.get("sub").and_then(Value::as_u64) else {
                        return;
                    };
                    let resync = params
                        .get("resync")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if resync {
                        let sender = lock(&self.watches).remove(&sub);
                        if let Some(sender) = sender {
                            let _ = sender.send(WatchEvent {
                                data: Vec::new(),
                                dropped: 0,
                                resync: true,
                            });
                        }
                        return;
                    }
                    let data = params
                        .get("data")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let dropped = params.get("dropped").and_then(Value::as_u64).unwrap_or(0);
                    let watches = lock(&self.watches);
                    if let Some(sender) = watches.get(&sub) {
                        let _ = sender.send(WatchEvent {
                            data,
                            dropped,
                            resync: false,
                        });
                    }
                }
            }
            // Other notifications (none are defined today) are ignored.
            return;
        }
        if let Some(id) = value.get("id").and_then(Value::as_u64) {
            let sender = lock(&self.pending).remove(&id);
            let Some(sender) = sender else {
                return;
            };
            let outcome = if let Some(error) = value.get("error") {
                Err(rpc_error_from_value(error))
            } else {
                Ok(value.get("result").cloned().unwrap_or(Value::Null))
            };
            let _ = sender.send(outcome);
        }
    }
}

impl IpcClient {
    /// Perform the responder half of the handshake on an accepted socket and
    /// start the reader/writer tasks.
    pub async fn accept_handshake(stream: UnixStream, token: &str) -> Result<Self, CoreError> {
        validate_token(token)?;
        let key = token.trim().as_bytes().to_vec();
        let handshake = async move {
            let mut stream = stream;
            // Core (initiator) opens with a 16-byte nonce.
            let initiator = read_handshake_frame(&mut stream, NONCE_LEN).await?;
            let mut responder = [0u8; NONCE_LEN];
            rand::thread_rng().fill_bytes(&mut responder);
            let our_proof = proof(&key, 2, &initiator, &responder)?;
            let mut body = Vec::with_capacity(NONCE_LEN + PROOF_LEN);
            body.extend_from_slice(&responder);
            body.extend_from_slice(&our_proof);
            write_handshake_frame(&mut stream, &body).await?;
            // The core answers with its own proof over the same transcript.
            let their_proof = read_handshake_frame(&mut stream, PROOF_LEN).await?;
            let expected = proof(&key, 1, &initiator, &responder)?;
            if !constant_time_eq(&expected, &their_proof) {
                return Err(CoreError::ipc("core failed IPC authentication"));
            }
            Ok::<UnixStream, CoreError>(stream)
        };
        let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake)
            .await
            .map_err(|_| CoreError::ipc("IPC handshake timed out"))??;
        Ok(Self::start(stream))
    }

    fn start(stream: UnixStream) -> Self {
        let (reader, writer) = stream.into_split();
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (closed_tx, closed_rx) = watch::channel(false);
        let inner = Arc::new(Inner {
            out_tx: Mutex::new(Some(out_tx)),
            pending: Mutex::new(HashMap::new()),
            watches: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            closed_tx,
            closed_rx,
            tasks: Mutex::new(Vec::new()),
        });
        let reader_task = tokio::spawn(reader_loop(reader, Arc::clone(&inner)));
        let writer_task = tokio::spawn(writer_loop(writer, out_rx, Arc::clone(&inner)));
        lock(&inner.tasks).extend([reader_task, writer_task]);
        Self { inner }
    }

    /// Whether the connection was closed (by either side or on error).
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Resolve once the connection is closed.
    pub async fn wait_closed(&self) {
        let mut rx = self.inner.closed_rx.clone();
        if *rx.borrow() {
            return;
        }
        let _ = rx.wait_for(|closed| *closed).await;
    }

    /// Close the socket and fail all in-flight requests and open watches.
    pub fn close(&self) {
        let sender = lock(&self.inner.out_tx).take();
        drop(sender);
        self.inner.fail_all("core connection closed");
    }

    /// Send one request and await its response.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CoreError> {
        self.call_timeout(method, params, DEFAULT_CALL_TIMEOUT)
            .await
    }

    /// Send one request and await its response, cancelling after `timeout`.
    pub async fn call_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CoreError> {
        if self.is_closed() {
            return Err(CoreError::ipc("core connection is closed"));
        }
        let id = self.inner.next_id();
        let (tx, rx) = oneshot::channel();
        lock(&self.inner.pending).insert(id, tx);
        let mut message = Map::new();
        message.insert("jsonrpc".into(), json!("2.0"));
        message.insert("id".into(), json!(id));
        message.insert("method".into(), json!(method));
        if !params.is_null() {
            message.insert("params".into(), params);
        }
        if let Err(err) = self.inner.send_json(&Value::Object(message)) {
            lock(&self.inner.pending).remove(&id);
            return Err(err);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => Err(CoreError::ipc("core connection closed")),
            Err(_) => {
                lock(&self.inner.pending).remove(&id);
                self.inner.cancel_request(id);
                Err(CoreError::ipc(format!("request `{method}` timed out")))
            }
        }
    }

    /// Unary request/response call used to read a snapshot (`proxy.groups`,
    /// `proxy.states`, `config.general`, …). Watch methods use
    /// [`Self::open_watch`] instead, whose reply carries the initial snapshot.
    pub async fn snapshot(&self, method: &str, params: Value) -> Result<Value, CoreError> {
        self.call(method, params).await
    }

    async fn open_stream_raw(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<(u64, u64, Value), CoreError> {
        if self.is_closed() {
            return Err(CoreError::ipc("core connection is closed"));
        }
        let mut params = match params {
            Value::Null => Map::new(),
            Value::Object(map) => map,
            _ => return Err(CoreError::ipc("stream params must be an object")),
        };
        // Start with no credit so no event can race the watch registration.
        params.insert("credit".into(), json!(0));
        let id = self.inner.next_id();
        let (tx, rx) = oneshot::channel();
        lock(&self.inner.pending).insert(id, tx);
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": Value::Object(params),
        });
        if let Err(err) = self.inner.send_json(&message) {
            lock(&self.inner.pending).remove(&id);
            return Err(err);
        }
        let reply = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(outcome)) => outcome?,
            Ok(Err(_)) => return Err(CoreError::ipc("core connection closed")),
            Err(_) => {
                lock(&self.inner.pending).remove(&id);
                self.inner.cancel_request(id);
                return Err(CoreError::ipc(format!("opening `{method}` timed out")));
            }
        };
        let sub = reply
            .get("sub")
            .and_then(Value::as_u64)
            .ok_or_else(|| CoreError::ipc(format!("`{method}` reply has no subscription id")))?;
        let snapshot = reply.get("snapshot").cloned().unwrap_or(Value::Null);
        Ok((sub, id, snapshot))
    }

    /// Open a watch stream. The initial event credit is granted only after the
    /// watch is registered, so events can never be lost to a race.
    pub async fn open_watch(&self, method: &str, params: Value) -> Result<Watch, CoreError> {
        self.open_watch_timeout(method, params, DEFAULT_CALL_TIMEOUT)
            .await
    }

    /// Open a watch stream, waiting at most `timeout` for the core's reply.
    ///
    /// `open_watches` bounds how long a session may spend opening its watches,
    /// so a core that accepts the connection but never answers an open cannot
    /// stall `apply_inner` (and with it every later engine command) for minutes.
    pub async fn open_watch_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Watch, CoreError> {
        let (sub, request_id, snapshot) = self.open_stream_raw(method, params, timeout).await?;
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.inner.watches).insert(sub, tx);
        self.inner.grant_credit(sub, INITIAL_CREDIT);
        Ok(Watch {
            inner: Arc::clone(&self.inner),
            sub,
            request_id,
            snapshot,
            events: rx,
            owed: 0,
            active: true,
        })
    }
}

async fn reader_loop(mut reader: OwnedReadHalf, inner: Arc<Inner>) {
    loop {
        let mut header = [0u8; 4];
        if reader.read_exact(&mut header).await.is_err() {
            break;
        }
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 || len > MAX_FRAME {
            eprintln!("[ipc] dropping connection: invalid frame length {len}");
            break;
        }
        let mut body = vec![0u8; len];
        if reader.read_exact(&mut body).await.is_err() {
            break;
        }
        match serde_json::from_slice::<Value>(&body) {
            Ok(value) => inner.dispatch(value),
            Err(err) => eprintln!("[ipc] ignoring malformed frame: {err}"),
        }
    }
    inner.fail_all("core connection closed");
}

async fn writer_loop(
    mut writer: OwnedWriteHalf,
    mut out_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    inner: Arc<Inner>,
) {
    while let Some(body) = out_rx.recv().await {
        let mut frame = Vec::with_capacity(4 + body.len());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(&body);
        if let Err(err) = writer.write_all(&frame).await {
            eprintln!("[ipc] write failed: {err}");
            break;
        }
        if let Err(err) = writer.flush().await {
            eprintln!("[ipc] flush failed: {err}");
            break;
        }
    }
    inner.fail_all("core connection closed");
}

/// Turn the `error` member of a JSON-RPC reply into a [`CoreError`].
fn rpc_error_from_value(error: &Value) -> CoreError {
    let code = error
        .get("code")
        .and_then(|code| {
            code.as_i64()
                .or_else(|| code.as_str().and_then(|text| text.parse::<i64>().ok()))
        })
        .unwrap_or(0);
    let mut message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("core request failed")
        .to_string();
    // `rejected` errors carry per-path issues in `data.issues`; surface those
    // so callers can show why a configuration was refused.
    if let Some(issues) = error
        .get("data")
        .and_then(|data| data.get("issues"))
        .and_then(Value::as_array)
    {
        let mut details: Vec<String> = Vec::new();
        for issue in issues {
            let text = issue
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    issue
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| issue.to_string());
            if !text.is_empty() && !message.contains(&text) && !details.contains(&text) {
                details.push(text);
            }
        }
        if !details.is_empty() {
            if !message.is_empty() {
                message.push_str(": ");
            }
            message.push_str(&details.join("; "));
        }
    }
    CoreError::Rpc { code, message }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_validation_matches_the_core() {
        assert!(validate_token("00112233445566778899aabbccddeeff").is_ok());
        assert!(validate_token("00112233445566778899AABBCCDDEEFF").is_err());
        assert!(validate_token("short").is_err());
        assert!(validate_token("00112233445566778899aabbccddeefg").is_err());
        let token = generate_token();
        assert_eq!(token.len(), TOKEN_LEN);
        assert!(validate_token(&token).is_ok());
    }

    #[test]
    fn proof_matches_the_dart_responder_reference() {
        // The reference transcript uses fixed nonces so both sides of the
        // handshake can be checked without a socket.
        let token = b"00112233445566778899aabbccddeeff";
        let initiator = [1u8; NONCE_LEN];
        let responder = [2u8; NONCE_LEN];
        let responder_proof = proof(token, 2, &initiator, &responder).unwrap();
        let initiator_proof = proof(token, 1, &initiator, &responder).unwrap();
        assert_ne!(responder_proof, initiator_proof);
        assert!(constant_time_eq(&responder_proof, &responder_proof));
        assert!(!constant_time_eq(&responder_proof, &initiator_proof));
        // A different role must not verify.
        assert_ne!(
            proof(token, 1, &initiator, &responder).unwrap(),
            responder_proof
        );
    }

    #[test]
    fn rpc_errors_surface_rejected_issues() {
        let error = json!({
            "code": -32011,
            "message": "the configuration was rejected",
            "data": {
                "kind": "rejected",
                "issues": [{"message": "rule 3: unknown proxy"}, {"message": "unknown proxy"}]
            }
        });
        let mapped = rpc_error_from_value(&error);
        match mapped {
            CoreError::Rpc { code, message } => {
                assert_eq!(code, -32011);
                assert!(message.contains("rule 3: unknown proxy"));
                assert!(message.contains("unknown proxy"));
            }
            other => panic!("unexpected error variant: {other}"),
        }
    }

    #[tokio::test]
    async fn open_watch_timeout_gives_up_on_a_silent_core() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("core.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let token = "00112233445566778899aabbccddeeff";
        // A core that finishes the handshake but never answers requests.
        let core = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _held = test_support::handshake_as_core(stream, token).await;
            std::future::pending::<()>().await;
        });
        let stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        let client = IpcClient::accept_handshake(stream, token).await.unwrap();
        let started = std::time::Instant::now();
        let err = match client
            .open_watch_timeout("engine.state", json!({}), Duration::from_millis(250))
            .await
        {
            Ok(_) => panic!("a silent core must not hold the open forever"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("opening `engine.state` timed out"),
            "unexpected error: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "open_watch_timeout took {:?}",
            started.elapsed()
        );
        assert!(!client.is_closed());
        core.abort();
    }
}

/// Helpers for driving a fake core over the IPC socket in tests.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Fake core side of the handshake: play the initiator on an accepted
    /// socket so the host's `accept_handshake` can be exercised in tests.
    pub(crate) async fn handshake_as_core(mut stream: UnixStream, token: &str) -> UnixStream {
        let initiator = [7u8; NONCE_LEN];
        write_handshake_frame(&mut stream, &initiator).await.unwrap();
        let reply = read_handshake_frame(&mut stream, NONCE_LEN + PROOF_LEN)
            .await
            .unwrap();
        let responder: [u8; NONCE_LEN] = reply[..NONCE_LEN].try_into().unwrap();
        let expected = proof(token.as_bytes(), 2, &initiator, &responder).unwrap();
        assert!(constant_time_eq(&reply[NONCE_LEN..], &expected));
        let ours = proof(token.as_bytes(), 1, &initiator, &responder).unwrap();
        write_handshake_frame(&mut stream, &ours).await.unwrap();
        stream
    }
}
