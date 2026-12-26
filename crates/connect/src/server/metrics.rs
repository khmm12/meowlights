//! Prometheus text format. Fixed series only: no identities, addresses or user input.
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

impl Service {
    fn metrics(&self) -> Result<String> {
        let count = self.deck.library.revisions()?.len();
        let (status, totals) = {
            let mut player = self.player.lock().unwrap();
            (player.status(), player.totals.clone())
        };
        let mut out = String::new();
        macro_rules! metric {
            ($name:literal,$kind:literal,$help:literal,$val:expr) => {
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
                        $kind,
                        "\nmeowlights_",
                        $name,
                        " {}"
                    ),
                    $val
                )?
            };
        }
        metric!(
            "snapshot_timestamp_seconds",
            "gauge",
            "Unix time of sample collection.",
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs()
        );
        metric!(
            "live",
            "gauge",
            "Whether a hardware output is configured.",
            u8::from(self.deck.device.is_some())
        );
        metric!(
            "following",
            "gauge",
            "Whether automatic playback follows controller power cycles.",
            u8::from(status["following"] == true)
        );
        metric!(
            "playing",
            "gauge",
            "Whether the current session is playing.",
            u8::from(status["state"] == "playing")
        );
        metric!(
            "failed",
            "gauge",
            "Whether the last session ended with an error and no new session is active.",
            u8::from(status["state"] == "failed")
        );
        metric!(
            "target_fps",
            "gauge",
            "Configured frames per second.",
            self.fps
        );
        metric!(
            "leds",
            "gauge",
            "Output addresses in the render target.",
            self.deck.library.target.map.leds()
        );
        metric!(
            "approved",
            "gauge",
            "Cycles approved for playback.",
            self.deck.approved.len()
        );
        metric!(
            "library_revisions",
            "gauge",
            "Published project revisions.",
            count
        );
        metric!(
            "sessions_total",
            "counter",
            "Playback workers started.",
            totals.sessions.load(Relaxed)
        );
        metric!(
            "frames_total",
            "counter",
            "Successful frame pump calls including simulated playback, not UDP acknowledgements.",
            totals.frames.load(Relaxed)
        );
        metric!(
            "skipped_frames_total",
            "counter",
            "Frame slots skipped by the playback clock.",
            totals.skipped.load(Relaxed)
        );
        metric!(
            "playback_failures_total",
            "counter",
            "Sessions ending with an error.",
            totals.failures.load(Relaxed)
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
