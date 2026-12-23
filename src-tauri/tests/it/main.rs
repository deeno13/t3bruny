//! Tests across the app's boundaries: a mock Bruny over HTTP and an executable fake `bruny`.

mod app;
#[cfg(unix)]
mod cli;
mod events;
#[cfg(unix)]
mod lifecycle;
mod live;
#[cfg(unix)]
mod port_links;
mod proxy;
mod rest;
mod support;
#[cfg(unix)]
mod transport;
