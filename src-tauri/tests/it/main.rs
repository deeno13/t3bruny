//! Tests across the app's boundaries: a mock Bruny over HTTP and an executable fake `bruny`.

mod app;
mod catalog;
#[cfg(unix)]
mod cli;
#[cfg(unix)]
mod connect;
mod events;
#[cfg(unix)]
mod idle_nudge;
mod idle_policy;
mod invariants;
#[cfg(unix)]
mod launchers;
#[cfg(unix)]
mod lifecycle;
mod live;
#[cfg(unix)]
mod mcp;
#[cfg(unix)]
mod port_links;
#[cfg(unix)]
mod projects;
#[cfg(unix)]
mod provision;
mod proxy;
#[cfg(unix)]
mod proxy_cache;
mod rest;
#[cfg(unix)]
mod snapshots;
#[cfg(unix)]
mod staleness_and_links;
mod support;
#[cfg(unix)]
mod sync;
#[cfg(unix)]
mod transport;
#[cfg(unix)]
mod worker_pool;
