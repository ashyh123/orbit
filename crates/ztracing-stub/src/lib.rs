//! A stand-in for Zed's `ztracing` crate, which is GPL-3.0-or-later.
//!
//! The vendored gpui and sum_tree mark hot functions with
//! `#[ztracing::instrument]` for Zed's Tracy profiling. Zed only records
//! anything when built with `--cfg ztracing`; every other build compiles the
//! calls away. Linking the real crate would still make the browser a GPL-3
//! combined work, so this crate offers the same call surface, written from
//! scratch, and does nothing.

pub use ztracing_stub_macro::instrument;
