rust_i18n::i18n!("locales", fallback = "en");

pub(crate) mod agent;
mod ai;
#[cfg(feature = "desktop")]
pub mod config;
#[cfg(feature = "desktop")]
pub mod config_schema;
#[cfg(feature = "desktop")]
mod doc_graphics;
#[cfg(feature = "desktop")]
pub mod docs;
mod git;
#[cfg(feature = "desktop")]
mod image_viewer;
#[cfg(feature = "desktop")]
pub mod indentation;
#[cfg(feature = "desktop")]
pub mod instance;
mod language;
#[cfg(feature = "desktop")]
pub mod locale;
mod locator;
#[cfg(feature = "desktop")]
pub mod lsp;
mod network;
#[cfg(feature = "desktop")]
pub mod panic_log;
mod paths;
mod process;
#[cfg(any(feature = "desktop", target_os = "linux"))]
mod process_memory;
#[path = "terminal/pty.rs"]
mod pty;
pub mod remote;
pub mod repository;
#[cfg(feature = "desktop")]
mod resource_cache;
#[cfg(feature = "desktop")]
mod session;
#[cfg(feature = "desktop")]
mod symbols;
#[cfg(feature = "desktop")]
pub mod tabs;
#[cfg(feature = "desktop")]
mod terminal;
#[cfg(all(test, feature = "desktop"))]
mod test_support;
#[cfg(feature = "desktop")]
pub mod workspace;
