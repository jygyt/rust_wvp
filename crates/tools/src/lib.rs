//! M5 release readiness toolchain: 50/100/300/500-channel stress benchmark,
//! legacy WVP-GB28181-Pro database & recording index migration CLI, and
//! automated parity/diff report generator against `docs/parity.md`.

pub mod migrate;
pub mod parity_report;
pub mod stress;
