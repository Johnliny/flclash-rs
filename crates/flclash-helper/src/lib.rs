//! Privileged helper for FlClash RS.
//!
//! The helper is a small root daemon installed as a systemd service
//! (`flclash-rs-helper.service`) by the desktop app through `pkexec`/`sudo`.
//! The unprivileged host asks it to start the Concord core with a real-UID /
//! effective-root split (or plain root) so the core can open TUN devices while
//! files it writes stay owned by the invoking user.
//!
//! Modules:
//! * [`protocol`] — wire types, constants and validation shared with the host.
//! * [`client`] — blocking HTTP-over-Unix-socket client used by the host.
//! * [`core`] — managed core lifecycle (verify, spawn, stop, reap).
//! * [`hub`] — Unix-socket server, peer credential checks and routing.
//! * [`linux`] — unit file rendering, install/uninstall and CLI `run` loop.

pub mod client;
pub mod core;
pub mod hub;
pub mod linux;
pub mod protocol;
