//! Reach is a peer remote desktop. Each install listens and dials. The
//! session protocol is a versioned frame stream inside TLS 1.3, so a later
//! internet path only has to supply a connected byte stream.

pub mod discover;
pub mod geom;
pub mod host;
pub mod identity;
pub mod keys;
pub mod priority;
pub mod proto;
pub mod quality;
pub mod script;
pub mod service;
pub mod session;
pub mod transport;

pub fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}
