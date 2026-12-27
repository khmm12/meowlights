//! Private, opt-in HTTPS API. No arbitrary remote commands, paths or compilation.
mod auth;
pub mod bonjour;
mod client;
pub mod config;
pub mod devices;
mod player;
mod server;
use anyhow::{Result, ensure};
pub use auth::{Role, init, invite, revoke};
pub use client::{Client, health, pair};
use serde::{Deserialize, Serialize};
pub use server::{ServerOptions, Settings, run, run_with_options};
use std::net::SocketAddrV4;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    listen: SocketAddrV4,
    certificate: String,
}
fn private(addr: SocketAddrV4) -> Result<()> {
    let ip = addr.ip();
    ensure!(
        addr.port() != 0
            && (ip.is_loopback()
                || ip.is_private()
                || matches!(ip.octets(), [100, 64..=127, _, _])),
        "expected a loopback, private or tailnet IPv4 address and fixed port"
    );
    Ok(())
}
// Used both when loading the manifest and before constructing a client URL.
fn valid_target(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}
fn valid(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}
