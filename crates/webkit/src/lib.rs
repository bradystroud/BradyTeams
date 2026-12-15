//! The built-in WebKit view of macOS as a session transport: the Teams page runs in an in-process
//! `WKWebView` with its own persistent data store, and the session's CDP calls are carried out
//! with WebKit's own API. Only the macOS host touches WebKit; the translation is plain Rust.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

mod command;
mod cookies;
#[cfg(target_os = "macos")]
mod host;
mod park;
mod policy;
#[cfg(target_os = "macos")]
mod store;
mod transport;

#[cfg(target_os = "macos")]
pub use host::{HostConfig, shut_down, start};
pub use policy::{Rules, data_store_id, safari_application_name, trusted_binding_origin};
#[cfg(target_os = "macos")]
pub use store::remove_data_stores;
pub use transport::{HostState, WebKitTransport};
