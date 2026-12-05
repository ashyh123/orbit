//! How an agent outside Orbit reaches the browser.
//!
//! Orbit has no AI in it. With Settings › Experimental › Let agents use
//! Orbit on, it listens on a Unix socket in its profile folder, and an agent
//! such as Claude Code runs `orbit mcp`, which speaks MCP to the agent and this
//! crate's [`protocol`] to Orbit. See `docs/agents.md`.
//!
//! - [`protocol`]: the lines both ends exchange, and where the socket is.
//! - [`socket`]: the checks both ends make on the socket and on each other.
//! - `client`: one connection to Orbit, for `orbit mcp` and `orbit call`.
//! - `mcp` and [`tools`]: the MCP server, and the tools it offers.
//! - [`scope`]: the guardrails an agent may declare for itself.

#[cfg(feature = "cli")]
pub mod audit;
#[cfg(all(unix, feature = "cli"))]
pub mod client;
#[cfg(all(unix, feature = "cli"))]
pub mod doctor;
#[cfg(unix)]
pub mod install;
#[cfg(all(unix, feature = "cli"))]
pub mod mcp;
pub mod protocol;
pub mod record;
pub mod scope;
#[cfg(all(unix, feature = "script"))]
pub mod script;
#[cfg(all(unix, feature = "cli"))]
pub mod setup;
#[cfg(feature = "cli")]
pub mod skill;
pub mod skills_store;
#[cfg(unix)]
pub mod socket;
pub mod tools;
