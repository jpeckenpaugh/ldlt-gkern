//! GKH Adapter Protocol v1 host (`gkh-adapter/1.0`).

pub mod budget;
pub mod engine;
pub mod error;
pub mod exec;
pub mod policy;
pub mod receipt;
pub mod sidecar;
pub mod wasm;

pub const PROTOCOL_VERSION: &str = "gkh-adapter/1.0";
pub const HOST_VERSION: &str = "gkh-adapter-host 0.1.0 (gkh-adapter/1.0)";

pub use budget::{enforce_budget, estimate, shrink, ESTIMATE_METHOD};
pub use engine::{perform_bench, perform_discover, perform_invoke, AdapterSession, DEFAULT_BUDGET};
pub use error::{
    error_envelope, is_valid_error_code, normalize_adapter_error, payload_envelope, HostError,
};
pub use exec::{exec_broker, format_timeout_seconds, HostContext};
pub use policy::{
    build_discovery_catalog, load_descriptor, load_policy, validate_and_prepare_args,
    validate_manifest, Descriptor, Limits, ManifestInfo, Permissions, Policy,
};
pub use receipt::{
    canonical_json, canonical_json_string, format_rfc3339_utc_micros, now_rfc3339_micros,
    CommandReceipt,
};
