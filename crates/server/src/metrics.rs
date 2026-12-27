//! Fixed metric families. Only validated local rig IDs become labels, never addresses or credentials.
use super::Service;
use anyhow::Result;
use std::{
    fmt::Write as _,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{SystemTime, UNIX_EPOCH},
};

struct Sample<'a> {
    output: &'a super::Output,
    label: String,
    status: serde_json::Value,
    totals: Arc<crate::sessions::Counters>,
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
            "reauthentications_total",
            "counter",
            "Verified controller reauthentications, excluding the initial login.",
            s.totals.reauthentications.load(Relaxed)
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
            "buffer_fill_ratio",
            "gauge",
            "Fraction of the prefetch queue filled at the last sample.",
            f64::from_bits(s.totals.fill.load(Relaxed))
        );
        series!(
            s,
            "buffer_underruns_total",
            "counter",
            "Playback slots repeating a previous frame because rendering fell behind.",
            s.totals.underruns.load(Relaxed)
        );
        series!(
            s,
            "render_duration_seconds",
            "gauge",
            "Time spent rendering the last frame.",
            s.totals.render_ns.load(Relaxed) as f64 / 1e9
        );
        series!(
            s,
            "render_errors_total",
            "counter",
            "Runtime scene rendering failures.",
            s.totals.render_errors.load(Relaxed)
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
}
