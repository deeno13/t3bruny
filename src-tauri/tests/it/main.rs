//! Tests across the app's boundaries: a mock Bruny over HTTP and an executable fake `bruny`.

mod app;
#[cfg(unix)]
mod cli;
mod events;
mod live;
mod rest;
mod support;
