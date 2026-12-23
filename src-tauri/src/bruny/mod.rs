//! The hybrid Bruny provider: REST for status and lifecycle, the `bruny` CLI for what only it can
//! do (ADR-0004).

pub mod auth;
pub mod cli;
pub mod operations;
pub mod rest;

pub use auth::{AuthEnv, AuthSource, Credentials};
pub use cli::BrunyCli;
pub use operations::{Operation, VmAction};
pub use rest::{
    BrunyApiError, BrunyEvent, BrunyRestClient, Image, MetricPoint, Plan, PowerState, Region, Vm,
    VmMetrics,
};
