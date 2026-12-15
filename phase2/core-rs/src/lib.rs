//! GKH Phase 2 Rust core parity crate (`gkh-phase2/1.0`).
//!
//! Core primitive modules only. Later implementers add kernel/audit/scenario/
//! main/plugins/bridge modules and extend this file.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod audit;
pub mod bridge;
pub mod context_graph;
pub mod error;
pub mod json;
pub mod kernel;
pub mod ledger;
pub mod plugins;
pub mod receipts;
pub mod responses;
pub mod scenario;
pub mod sqlite;

pub const PROTOCOL_VERSION: &str = "gkh-phase2/1.0";

pub const VERSION: &str = "0.1.0";

pub const VERSION_STRING: &str = "gkh-core-rs 0.1.0 (gkh-phase2/1.0)";

pub use error::{KernelError, Result};
