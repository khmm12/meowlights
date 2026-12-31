//! Explicit, local discovery and read-only capture of an existing controller setup.
mod udp;

use crate::{
    Target,
    control::{Control, Http, HttpStatus},
    lease::Lease,
};
use anyhow::{Context, Result, ensure};
use meowlights_core::Layout;
use serde::Serialize;
use serde_json::Value;
use std::{net::Ipv4Addr, sync::atomic::AtomicU64, thread, time::Duration};

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Local IPv4 address to bind for UDP discovery. Unused by a direct gestalt probe.
    pub interface: Option<Ipv4Addr>,
    /// Skip UDP and inspect only this private IPv4 address.
    pub address: Option<Ipv4Addr>,
    /// Loopback-only discovery UDP, control HTTP, and streaming UDP ports.
    pub fixture: Option<(u16, u16, u16)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Candidate {
    pub uid: String,
    pub name: String,
    pub ip: Ipv4Addr,
    pub code: String,
    pub count: usize,
}

impl Options {
    fn validate(&self) -> Result<()> {
        if let Some((discovery, http, stream)) = self.fixture {
            ensure!(
                [discovery, http, stream].iter().all(|&port| port > 1023)
                    && self.interface.is_none_or(|ip| ip.is_loopback())
                    && self.address.is_none_or(|ip| ip.is_loopback()),
                "fixtures require loopback IPv4 addresses and ports above 1023"
            );
        } else {
            ensure!(
                self.interface.is_none_or(|ip| ip.is_private())
                    && self.address.is_none_or(|ip| ip.is_private()),
                "discovery requires private IPv4 addresses"
            );
        }
        Ok(())
    }

    fn http_port(&self) -> Option<u16> {
        self.fixture.map(|(_, http, _)| http)
    }
}

/// One unauthenticated gestalt per verified UDP source (or per explicit address).
pub fn discover(options: &Options) -> Result<Vec<Candidate>> {
    options.validate()?;
    let port = options.http_port().unwrap_or(80);
    if let Some(ip) = options.address {
        return inspect(ip, port, None).map(|item| vec![item]);
    }
    let peers = udp::discover(options)?;
    let results = thread::scope(|scope| {
        let workers = peers
            .into_iter()
            .map(|(ip, id)| {
                thread::Builder::new().spawn_scoped(scope, move || inspect(ip, port, Some(&id)))
            })
            .collect::<std::io::Result<Vec<_>>>()
            .context("could not start controller discovery")?;
        let mut results = Vec::new();
        for worker in workers {
            if let Ok(item) = worker
                .join()
                .map_err(|_| anyhow::anyhow!("controller discovery worker failed"))?
            {
                results.push(item);
            }
        }
        Ok::<_, anyhow::Error>(results)
    })?;
    // Keep conflicting identities visible: discarding them could redirect a
    // UID selector to a different device whose friendly name matches it.
    Ok(results)
}

fn inspect(ip: Ipv4Addr, port: u16, broadcast_id: Option<&str>) -> Result<Candidate> {
    let response = Http::new(ip, port, Duration::from_millis(1200)).request("gestalt", None, "")?;
    let uid = response["uuid"]
        .as_str()
        .filter(|uid| valid_uid(uid))
        .context("controller has no usable device UID")?;
    let code = text(&response["product_code"], 128).context("missing controller product code")?;
    let count = response["number_of_led"].as_u64().unwrap_or(0);
    ensure!(
        response["bytes_per_led"] == 4
            && response["led_profile"] == "RGBW"
            && (2..=4096).contains(&count),
        "controller is not a supported RGBW device"
    );
    Ok(Candidate {
        uid: uid.to_owned(),
        name: text(&response["device_name"], 32)
            .or(broadcast_id)
            .unwrap_or(uid)
            .to_owned(),
        ip,
        code: code.to_owned(),
        count: count as usize,
    })
}

fn text(value: &Value, max: usize) -> Option<&str> {
    value.as_str().filter(|s| valid_text(s, max))
}

fn valid_text(value: &str, max: usize) -> bool {
    value.len() <= max && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn valid_uid(uid: &str) -> bool {
    valid_text(uid, 128) && uid != "00000000-0000-0000-0000-000000000000"
}

/// Prefer the exact UID; otherwise require a unique exact name.
pub fn select<'a>(items: &'a [Candidate], selector: &str) -> Result<&'a Candidate> {
    let by_uid = items.iter().any(|item| item.uid == selector);
    let mut matches = items
        .iter()
        .filter(|item| selector == if by_uid { &item.uid } else { &item.name });
    let item = matches
        .next()
        .context("no controller with that UID or name")?;
    ensure!(
        matches.next().is_none() && items.iter().filter(|c| c.uid == item.uid).count() == 1,
        "ambiguous controller selector; use an exact UID"
    );
    Ok(item)
}

/// Capture a pin and optional geometry without reading the playlist or changing
/// controller mode or layout.
/// Login invalidates any session outside the protected local controller lease.
pub fn capture(candidate: &Candidate, options: &Options) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
    options.validate()?;
    ensure!(
        options.address.is_none_or(|ip| ip == candidate.ip)
            && if options.fixture.is_some() {
                candidate.ip.is_loopback()
            } else {
                candidate.ip.is_private()
            },
        "controller address is outside the configured discovery scope"
    );
    ensure!(
        valid_uid(&candidate.uid)
            && valid_text(&candidate.code, 128)
            && (2..=4096).contains(&candidate.count),
        "invalid controller identity"
    );
    let mut pin = Target {
        ip: candidate.ip,
        uid: candidate.uid.clone(),
        code: candidate.code.clone(),
        count: candidate.count,
        fw: String::new(),
        playlist: None,
        http_port: options.http_port(),
        udp_port: options.fixture.map(|(_, _, stream)| stream),
    };
    let token = AtomicU64::new(0);
    let mut auth = Default::default();
    let (fw, geometry) = {
        let mut control = Control::new(&pin, &token, &mut auth);
        control.identity()?;
        // Unlike playback or uploads, this doesn't clear a pending plan.
        let _lease = Lease::acquire(&pin)?;
        control.login()?;
        let firmware = control.get_once("fw/version")?;
        let fw = text(&firmware["version"], 128).context("missing controller firmware version")?;
        let saved = saved_geometry(&control, pin.count)?;
        ensure!(
            saved == saved_geometry(&control, pin.count)?,
            "saved controller layout changed during capture"
        );
        let geometry = match saved {
            SavedGeometry::Present(map) => Some(map),
            SavedGeometry::NotFound | SavedGeometry::Empty => None,
        };
        (fw.to_owned(), geometry)
    };
    pin.fw = fw;
    let pin = serde_json::to_vec(&pin)?;
    Target::parse(&pin, candidate.count)?;
    Ok((pin, geometry))
}

#[derive(PartialEq)]
enum SavedGeometry {
    Present(Vec<u8>),
    NotFound,
    Empty,
}

fn saved_geometry(control: &Control<'_>, count: usize) -> Result<SavedGeometry> {
    let response = match control.get_once("led/layout/full") {
        Err(e)
            if e.downcast_ref::<HttpStatus>()
                .is_some_and(|e| e.status == 404) =>
        {
            return Ok(SavedGeometry::NotFound);
        }
        response => response?,
    };
    if response["coordinates"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        return Ok(SavedGeometry::Empty);
    }
    let bytes = serde_json::to_vec(&response)?;
    let saved = Layout::geometry_only(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid saved controller geometry"))?;
    let layout = Layout::parse(&saved).context("expected a valid saved linear, 2D or 3D layout")?;
    ensure!(
        layout.leds() == count,
        "saved layout LED count differs from controller identity"
    );
    Ok(SavedGeometry::Present(saved))
}

#[cfg(test)]
mod tests;
