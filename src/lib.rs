//! `m1-mcp` — a Model Context Protocol server exposing the MoTeC M1 script
//! toolchain to AI agents.
//!
//! It wraps the M1 toolchain **library crates** (`m1-typecheck`, `m1-lint`,
//! `m1-fmt`, `m1-can`) in-process and surfaces them as MCP tools so an agent editing
//! `.m1scr` scripts can look up M1 language semantics and run the analysers on
//! its own edits. See [`server::M1Server`] for the tool set.

pub mod analyze;
pub mod calibration;
pub mod can;
pub mod completeness;
pub mod doc;
pub mod impact;
mod inputs;
pub mod limits;
pub mod loader;
pub mod project_check;
pub mod server;
pub mod simulation;
mod snapshot;
pub mod symbols;

pub use server::M1Server;
