//! Standalone GPUI UI review engine, compositor, socket client, and MCP server.

#[cfg(unix)]
pub mod client;
pub mod compositor;
pub mod mcp;
pub mod protocol;

#[cfg(all(target_os = "macos", feature = "gpui"))]
pub mod engine;
#[cfg(all(target_os = "macos", feature = "gpui"))]
pub mod host;
#[cfg(all(target_os = "macos", feature = "gpui"))]
pub mod prompt;
#[cfg(all(target_os = "macos", feature = "gpui"))]
pub mod timeline;

#[cfg(all(target_os = "macos", feature = "gpui"))]
pub use engine::handle_request;
#[cfg(all(target_os = "macos", feature = "gpui"))]
pub use host::{HostSurface, OverlaySurface, UiReviewHost, WindowInfo};
#[cfg(all(target_os = "macos", feature = "gpui"))]
pub use prompt::install_prompt_builder;
pub use protocol::{code, PilotError};
