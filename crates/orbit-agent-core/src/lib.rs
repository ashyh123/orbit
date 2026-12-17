//! Pure, zero-GPUI, zero-CEF core for Sedna's agent subsystem.
//!
//! Holds input translation and scroll-settle tracking, accessibility snapshot
//! parsing and DOM/ref helpers, the network API index, security policy and
//! output sanitizer, the Unix socket server thread loop, and the pure audit
//! log core.

pub mod api_index;
pub mod audit;
pub mod input;
pub mod policy;
pub mod sanitizer;
pub mod server;
pub mod snapshot;
pub mod vault;
