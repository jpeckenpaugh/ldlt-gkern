//! GKH Phase 3 code-mode host library (`gkh-codemode/1.0`).
//!
//! Modules: extraction/compile-only validation, NDJSON JSON-RPC framing,
//! runner process management, scenario host (fixture/session/Kernel/verbs/
//! budgets/console/result assembly), and schema-aligned result helpers.

pub mod extract;
pub mod host;
pub mod protocol;
pub mod result;
pub mod runtime;

pub const VERSION: &str = "0.1.0";
pub const VERSION_STRING: &str = "gkh-code-mode-host 0.1.0 (gkh-codemode/1.0)";
pub const INPUT_SCHEMA_VERSION: &str = "gkh-codemode-input/1.0";
pub const RESULT_SCHEMA_VERSION: &str = "gkh-codemode-result/1.0";
pub const EXTRACT_SCHEMA_VERSION: &str = "gkh-codemode-extract/1.0";
