//! `m1-mcp` — a Model Context Protocol server exposing the MoTeC M1 script
//! toolchain to AI agents.
//!
//! It wraps the M1 toolchain **library crates** (`m1-typecheck`, `m1-lint`,
//! `m1-fmt`, `m1-can`, `m1-eval`) in-process. Agents can look up M1 semantics,
//! check scripts, run offline scenarios and compare project revisions.
//! See [`server::M1Server`] for the tool set.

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
