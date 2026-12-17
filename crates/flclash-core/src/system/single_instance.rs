//! Single-instance guard (flock + Unix socket wakeup).
//!
//! The first process to start acquires an exclusive `flock` on a runtime lock
//! file and then listens on a Unix socket. A second process sees the lock is
//! held, connects to the socket and writes `show\n`, which asks the running
//! instance to bring its window to the front.
//!
//! Lock location: `$XDG_RUNTIME_DIR/flclash-rs-gui.lock` and
//! `$XDG_RUNTIME_DIR/flclash-rs-gui.sock`, falling back to `paths.data_dir`
//! when `XDG_RUNTIME_DIR` is unset.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{CoreError, Result};
use crate::paths::Paths;

const SIGNAL_MESSAGE: &[u8] = b"show\n";
const SIGNAL_TIMEOUT: Duration = Duration::from_millis(500);

/// Returns `(lock_path, socket_path)` used for single-instance detection.
pub fn default_paths(paths: &Paths) -> (PathBuf, PathBuf) {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.data_dir.clone());
    (
        runtime.join("flclash-rs-gui.lock"),
        runtime.join("flclash-rs-gui.sock"),
    )
}

/// Held for as long as this process is the primary instance.
///
/// Dropping the guard releases the `flock` (the lock file itself is kept so
/// concurrent starters never race on creating/unlinking it).
pub struct InstanceGuard {
    file: File,
}

/// Acquire the single-instance lock.
///
/// Returns `Ok(None)` when another process already holds the lock, `Ok(Some)`
/// when this process became the primary instance.
pub fn try_acquire(lock_path: &Path) -> Result<Option<InstanceGuard>> {
    if let Some(parent) = lock_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(lock_path)?;

    // SAFETY: `file` owns a valid open file descriptor for the whole call.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        let would_block = err.raw_os_error() == Some(libc::EWOULDBLOCK)
            || err.kind() == std::io::ErrorKind::WouldBlock;
        if would_block {
            return Ok(None);
        }
        return Err(CoreError::other(format!(
            "failed to lock {}: {err}",
            lock_path.display()
        )));
    }

    // We own the lock now. Record the owning pid for diagnostics; a failed
    // write must not make us give up the lock.
    let _ = file.set_len(0);
    let mut writer = &file;
    let _ = writer.write_all(format!("{}\n", std::process::id()).as_bytes());
    let _ = writer.flush();

    Ok(Some(InstanceGuard { file }))
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: `self.file` is still open until `Drop` returns. Closing the
        // descriptor would also release the lock; unlocking explicitly is
        // cheap and makes the intent clear.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Ask the running instance to show its window.
///
/// Connects to `sock_path` and writes `show\n`. Returns `true` when the
/// message was handed to the socket, `false` when no instance is listening.
pub fn signal_existing(sock_path: &Path) -> bool {
    let Ok(mut stream) = UnixStream::connect(sock_path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(SIGNAL_TIMEOUT));
    stream.write_all(SIGNAL_MESSAGE).is_ok() && stream.flush().is_ok()
}

/// Listening end of the single-instance wakeup socket.
///
/// [`SignalListener::poll`] is non-blocking and safe to call from the GUI
/// loop; it returns `true` when at least one wakeup signal arrived since the
/// previous call.
pub struct SignalListener {
    listener: UnixListener,
    path: PathBuf,
}

impl SignalListener {
    /// Bind the wakeup socket, replacing a stale socket left by a crashed
    /// process. Fails when another live listener already owns the path.
    pub fn bind(sock_path: &Path) -> Result<Self> {
        if let Some(parent) = sock_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        if sock_path.exists() {
            // A live listener answers connect(); a stale socket file (or a
            // leftover regular file) does not and can be removed safely.
            match UnixStream::connect(sock_path) {
                Ok(_stream) => {
                    return Err(CoreError::other(format!(
                        "another instance is already listening on {}",
                        sock_path.display()
                    )));
                }
                Err(_) => {
                    let _ = std::fs::remove_file(sock_path);
                }
            }
        }
        let listener = UnixListener::bind(sock_path)?;
        if let Err(err) = listener.set_nonblocking(true) {
            let _ = std::fs::remove_file(sock_path);
            return Err(err.into());
        }
        // Only the current user needs access to the wakeup socket.
        let _ = std::fs::set_permissions(sock_path, std::fs::Permissions::from_mode(0o600));
        Ok(SignalListener {
            listener,
            path: sock_path.to_path_buf(),
        })
    }

    /// Non-blocking check for a wakeup signal.
    pub fn poll(&self) -> bool {
        let mut received = false;
        loop {
            match self.listener.accept() {
                Ok((mut stream, _addr)) => {
                    // Any connection is a wakeup signal. Drain the payload
                    // without ever blocking: signal_existing() writes `show\n`
                    // immediately after connecting.
                    let _ = stream.set_nonblocking(true);
                    let mut buf = [0u8; 64];
                    let _ = stream.read(&mut buf);
                    received = true;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    eprintln!("[flclash] instance socket accept failed: {err}");
                    break;
                }
            }
        }
        received
    }
}

impl Drop for SignalListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::test_support::env_lock;
    use std::time::Instant;

    fn wait_for_poll(listener: &SignalListener, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if listener.poll() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock = dir.path().join("nested").join("flclash.lock");
        let first = try_acquire(&lock)
            .expect("acquire should not error")
            .expect("first acquire should win");
        assert!(lock.is_file(), "lock file should be created");
        assert!(
            try_acquire(&lock).expect("second acquire").is_none(),
            "second acquire must fail while the first guard is held"
        );
        drop(first);
        assert!(
            try_acquire(&lock).expect("third acquire").is_some(),
            "lock must be released when the guard is dropped"
        );
    }

    #[test]
    fn lock_file_records_the_owner_pid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lock = dir.path().join("gui.lock");
        let guard = try_acquire(&lock).expect("acquire").expect("guard");
        let pid = std::process::id().to_string();
        let content = std::fs::read_to_string(&lock).expect("read lock file");
        assert_eq!(content.trim(), pid);
        drop(guard);
        let guard = try_acquire(&lock).expect("re-acquire").expect("guard");
        let content = std::fs::read_to_string(&lock).expect("read lock file");
        assert_eq!(content.trim(), pid, "pid must be rewritten, not appended");
        drop(guard);
    }

    #[test]
    fn signal_existing_writes_show_to_the_socket() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("gui.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let sock_clone = sock.clone();
        let sender = std::thread::spawn(move || signal_existing(&sock_clone));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "signal_existing never connected");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("accept failed: {err}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("read timeout");
        let mut payload = Vec::new();
        let mut chunk = [0u8; 16];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    payload.extend_from_slice(&chunk[..n]);
                    if payload.ends_with(b"\n") {
                        break;
                    }
                }
                Err(err) => panic!("read failed: {err}"),
            }
        }
        assert_eq!(payload, SIGNAL_MESSAGE);
        assert!(
            sender.join().expect("sender thread"),
            "signal_existing should succeed"
        );
    }

    #[test]
    fn listener_poll_reports_signals_from_multiple_clients() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("gui.sock");
        let listener = SignalListener::bind(&sock).expect("bind");
        assert!(!listener.poll(), "no signal before any client connects");

        assert!(signal_existing(&sock), "first signal");
        assert!(wait_for_poll(&listener, Duration::from_secs(2)));
        assert!(!listener.poll(), "signal must be consumed by poll");

        assert!(signal_existing(&sock), "second signal");
        assert!(wait_for_poll(&listener, Duration::from_secs(2)));

        // Two queued connections are coalesced into one poll() == true.
        assert!(signal_existing(&sock), "third signal");
        assert!(signal_existing(&sock), "fourth signal");
        std::thread::sleep(Duration::from_millis(50));
        assert!(listener.poll(), "queued signals should be reported");
        assert!(!listener.poll(), "queued signals should be drained");
    }

    #[test]
    fn bind_refuses_while_another_listener_is_active() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("gui.sock");
        let first = SignalListener::bind(&sock).expect("first bind");
        assert!(
            SignalListener::bind(&sock).is_err(),
            "a second listener must be refused while the first is alive"
        );
        drop(first);
        assert!(
            SignalListener::bind(&sock).is_ok(),
            "the socket path must be reusable after the listener is dropped"
        );
    }

    #[test]
    fn bind_replaces_a_stale_socket_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("gui.sock");
        // Simulate a crashed process: a socket file with nobody listening.
        let stale = UnixListener::bind(&sock).expect("stale bind");
        drop(stale); // std does not unlink the socket path on drop
        assert!(sock.exists());
        let listener = SignalListener::bind(&sock).expect("bind over stale socket");
        assert!(signal_existing(&sock));
        assert!(wait_for_poll(&listener, Duration::from_secs(2)));
    }

    #[test]
    fn bind_replaces_a_stale_regular_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("gui.sock");
        std::fs::write(&sock, b"leftover").expect("write leftover");
        let listener = SignalListener::bind(&sock).expect("bind over regular file");
        assert!(signal_existing(&sock));
        assert!(wait_for_poll(&listener, Duration::from_secs(2)));
    }

    #[test]
    fn drop_removes_the_socket_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("gui.sock");
        {
            let _listener = SignalListener::bind(&sock).expect("bind");
            assert!(sock.exists());
        }
        assert!(!sock.exists(), "listener drop must remove the socket file");
    }

    #[test]
    fn signal_existing_returns_false_when_nobody_listens() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.sock");
        assert!(!signal_existing(&missing));
        let stale = UnixListener::bind(&dir.path().join("stale.sock")).expect("bind");
        drop(stale);
        assert!(!signal_existing(&dir.path().join("stale.sock")));
    }

    #[test]
    fn default_paths_prefers_xdg_runtime_dir_and_falls_back_to_data_dir() {
        let _guard = env_lock();
        let prev = std::env::var_os("XDG_RUNTIME_DIR");
        let runtime = tempfile::tempdir().expect("tempdir");
        std::env::set_var("XDG_RUNTIME_DIR", runtime.path());
        let paths = Paths::discover();
        let (lock, sock) = default_paths(&paths);
        assert_eq!(lock, runtime.path().join("flclash-rs-gui.lock"));
        assert_eq!(sock, runtime.path().join("flclash-rs-gui.sock"));

        std::env::remove_var("XDG_RUNTIME_DIR");
        let (lock, sock) = default_paths(&paths);
        assert_eq!(lock, paths.data_dir.join("flclash-rs-gui.lock"));
        assert_eq!(sock, paths.data_dir.join("flclash-rs-gui.sock"));

        match prev {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
    }
}
