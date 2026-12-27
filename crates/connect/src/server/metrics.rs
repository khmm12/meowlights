//! Fixed metric families. Only validated local rig IDs become labels, never addresses or credentials.
use super::{Code, ConnectInfo, Service, State, header};
use anyhow::Result;
use axum::response::{IntoResponse, Response};
use std::{
    fmt::Write as _,
    io::Write as _,
    net::SocketAddr,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{SystemTime, UNIX_EPOCH},
};

struct Sample<'a> {
    output: &'a super::Output,
    label: String,
    status: serde_json::Value,
    totals: Arc<crate::player::Counters>,
}
impl Service {
    pub(super) fn metrics(&self) -> Result<String> {
        let count = self.library().revisions()?.len();
        let outputs = self.snapshot();
        let samples: Vec<_> = outputs
            .iter()
            .map(|output| {
                let mut player = output.player.lock().unwrap();
                Sample {
                    output,
                    label: output
                        .id
                        .as_ref()
                        .map(|id| format!(r#"{{target="{id}"}}"#))
                        .unwrap_or_default(),
                    status: player.status(),
                    totals: player.totals.clone(),
                }
            })
            .collect();
        let mut out = String::new();
        macro_rules! describe {
            ($name:literal,$kind:literal,$help:literal) => {
                writeln!(
                    out,
                    concat!(
                        "# HELP meowlights_",
                        $name,
                        " ",
                        $help,
                        "\n# TYPE meowlights_",
                        $name,
                        " ",
                        $kind
                    )
                )?
            };
        }
        macro_rules! metric {
            ($name:literal,$kind:literal,$help:literal,$val:expr) => {
                describe!($name, $kind, $help);
                writeln!(out, concat!("meowlights_", $name, " {}"), $val)?
            };
        }
        macro_rules! series {
            ($s:ident,$name:literal,$kind:literal,$help:literal,$val:expr) => {
                describe!($name, $kind, $help);
                for $s in &samples {
                    writeln!(out, concat!("meowlights_", $name, "{} {}"), $s.label, $val)?;
                }
            };
        }
        metric!(
            "snapshot_timestamp_seconds",
            "gauge",
            "Unix time of sample collection.",
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs()
        );
        metric!(
            "library_revisions",
            "gauge",
            "Published project revisions.",
            count
        );
        series!(
            s,
            "live",
            "gauge",
            "Whether a hardware output is configured.",
            u8::from(s.output.deck.device.is_some())
        );
        series!(
            s,
            "following",
            "gauge",
            "Whether automatic playback follows controller power cycles.",
            u8::from(s.status["following"] == true)
        );
        series!(
            s,
            "playing",
            "gauge",
            "Whether the current session is playing.",
            u8::from(s.status["state"] == "playing")
        );
        series!(
            s,
            "failed",
            "gauge",
            "Whether the last session ended with an error and no new session is active.",
            u8::from(s.status["state"] == "failed")
        );
        series!(
            s,
            "target_fps",
            "gauge",
            "Configured frames per second.",
            self.fps
        );
        series!(
            s,
            "leds",
            "gauge",
            "Output addresses in the render target.",
            s.output.deck.library.target.map.leds()
        );
        series!(
            s,
            "approved",
            "gauge",
            "Cycles approved for playback.",
            s.output.deck.approved.len()
        );
        series!(
            s,
            "sessions_total",
            "counter",
            "Playback workers started.",
            s.totals.sessions.load(Relaxed)
        );
        series!(
            s,
            "frames_total",
            "counter",
            "Successful frame pump calls including simulated playback, not UDP acknowledgements.",
            s.totals.frames.load(Relaxed)
        );
        series!(
            s,
            "skipped_frames_total",
            "counter",
            "Frame slots skipped by the playback clock.",
            s.totals.skipped.load(Relaxed)
        );
        series!(
            s,
            "playback_failures_total",
            "counter",
            "Sessions ending with an error.",
            s.totals.failures.load(Relaxed)
        );
        Ok(out)
    }
    pub(super) fn write_metrics(&self) -> Result<()> {
        if let Some(dir) = &self.metrics_dir {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            tmp.write_all(self.metrics()?.as_bytes())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                tmp.as_file()
                    .set_permissions(std::fs::Permissions::from_mode(0o644))?;
            }
            tmp.persist(dir.join("meowlights.prom"))?;
        }
        Ok(())
    }
}

pub(super) async fn scrape(
    State(s): State<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> Result<Response, Code> {
    let Some(allowed) = s.metrics_peer else {
        return Err(Code::NOT_FOUND);
    };
    if peer.ip() != allowed {
        return Err(Code::FORBIDDEN);
    }
    let permit = s
        .limit
        .clone()
        .try_acquire_owned()
        .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    let text = tokio::task::spawn_blocking(move || {
        let _guard = permit;
        s.metrics()
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or(Code::SERVICE_UNAVAILABLE)?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "text/plain; version=0.0.4; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        text,
    )
        .into_response())
}
