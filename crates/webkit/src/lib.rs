//! The built-in WebKit view of macOS as a session transport: the Teams page runs in an in-process
//! `WKWebView` with a memory-only data store, and the session's CDP calls are carried out with
//! WebKit's own API. The session survives restarts as a sealed snapshot of the store's cookies and
//! local storage. Only the macOS host touches WebKit; the translation and every decision are plain
//! Rust.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

mod command;
mod cookies;
mod flow;
#[cfg(target_os = "macos")]
mod host;
mod pages;
mod park;
mod policy;
mod saver;
mod sealed;
mod snapshot;
#[cfg(target_os = "macos")]
mod store;
mod transport;

#[cfg(target_os = "macos")]
pub use host::{HostConfig, available, before_exit, shut_down, start};
pub use pages::Pages;
pub use policy::{
    Rules, SessionItems, data_store_id, legacy_vault_entry, safari_application_name, session_items,
    snapshot_file, snapshot_key_entry,
};
pub use sealed::{KeySlot, LoadError, SealedFile, SessionVault};
#[cfg(target_os = "macos")]
pub use store::{RemovedStores, remove_all_data_stores, remove_data_stores};
pub use transport::{HostState, WebKitTransport};
