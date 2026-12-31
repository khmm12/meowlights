//! Every mutating request is single-shot. There is deliberately no DELETE path.
use super::{Bundle, Clip, State, Stored};
use crate::{Target, control::Control, lease::Lease};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs::File, io::Write, path::Path, sync::atomic::AtomicU64};

pub struct Approval<'a> {
    pub digest: &'a str,
    pub replace_playlist: bool,
    pub backup: &'a Path,
}

struct Session<'a> {
    api: Control<'a>,
    pin: &'a Target,
    playlist_uid: &'a str,
    bundle: &'a Bundle,
}
impl Session<'_> {
    fn movie_slots(&self) -> Result<u32> {
        let slots: u32 = serde_json::from_value(self.api.gestalt()?["max_movies"].clone())
            .context("controller did not report a valid max_movies capacity")?;
        ensure!(slots > 1, "controller lacks multi-movie storage");
        Ok(slots)
    }

    fn read(&mut self) -> Result<State> {
        let max_movies = self.movie_slots()?;
        let mode = self.api.mode()?;
        ensure!(
            matches!(mode.as_str(), "playlist" | "effect"),
            "expected playlist or effect, never RT or off"
        );
        self.api.check_map(&self.bundle.map)?;
        let state = State {
            fw: self.pin.fw.clone(),
            max_movies,
            mode,
            inventory: serde_json::from_value(self.api.get("movies")?)?,
            playlist: serde_json::from_value(self.api.get("playlist")?)?,
        };
        state.validate(self.pin.count)?;
        ensure!(
            state.playlist.unique_id == self.playlist_uid,
            "unexpected playlist UUID"
        );
        self.api.require(&state.mode)?;
        Ok(state)
    }
    fn uncertain(&mut self, step: &str, id: &str, error: anyhow::Error) -> anyhow::Error {
        // A record might exist even when its binary payload never arrived.
        let status = match self.api.get("movies") {
            Ok(v) => match v["movies"].as_array() {
                Some(rows) if rows.iter().any(|m| m["unique_id"] == id) => {
                    "UUID listed, bytes unverified"
                }
                Some(_) => "UUID not listed",
                None => "inventory invalid",
            },
            Err(_) => "inventory unavailable",
        };
        error.context(format!(
            "{step} {id}: {status}; stopped, do not retry blindly"
        ))
    }
    fn append(&mut self, before: &State, clip: &Clip) -> Result<State> {
        let uid = &clip.movie.unique_id;
        let alloc = self
            .api
            .write("movies/new", &serde_json::to_vec(&clip.movie)?)
            .and_then(|v| {
                let id: u32 =
                    serde_json::from_value(v["id"].clone()).context("allocation missing id")?;
                ensure!(
                    !before.inventory.movies.iter().any(|m| m.id == id),
                    "allocation reused an existing id"
                );
                Ok(id)
            });
        let id = alloc.map_err(|e| self.uncertain("movies/new", uid, e))?;
        if let Err(e) = self.api.write("movies/full", &clip.bytes) {
            return Err(self.uncertain("movies/full", uid, e));
        }
        let next = self
            .read()
            .with_context(|| format!("{uid} uploaded but unverified; inspect before retry"))?;
        let mut expected = before.clone();
        expected.inventory.movies.push(Stored {
            id,
            movie: clip.movie.clone(),
        });
        let free = next.inventory.available_frames;
        ensure!(
            free.checked_add(clip.movie.frames_number)
                .is_some_and(|n| n <= before.inventory.available_frames),
            "{uid}: capacity did not reflect the upload"
        );
        expected.inventory.available_frames = free;
        ensure!(
            expected == next,
            "{uid}: unexpected movie, playlist, mode or capacity readback; stopped"
        );
        Ok(next)
    }
    fn apply(
        &mut self,
        mut state: State,
        approval: Approval<'_>,
        report: &Value,
        lease: &mut Lease,
    ) -> Result<Value> {
        ensure!(
            report["budget"]["fits"] == true,
            "insufficient frames or movie slots"
        );
        let binding = report["binding"]
            .as_str()
            .context("no eligible changes; re-plan")?;
        let backup = approval
            .backup
            .to_str()
            .context("backup path must be UTF-8")?;
        let desired = self.bundle.playlist(&state)?;
        let replace = desired != state.playlist;
        ensure!(
            replace == approval.replace_playlist,
            "--replace-playlist must match the reviewed change"
        );
        lease.consume(approval.digest, binding)?;
        let mut file =
            File::create_new(approval.backup).context("use a fresh local backup path")?;
        file.write_all(&serde_json::to_vec_pretty(&state)?)?;
        file.sync_all()?;
        let mut saved = Vec::new();
        for (i, clip) in self.bundle.clips.iter().enumerate() {
            ensure!(
                state.budget(&self.bundle.clips[i..])["fits"] == true,
                "remaining clips no longer fit after {i} confirmed uploads; playlist untouched"
            );
            ensure!(
                self.read()? == state,
                "controller changed before upload {i}; stopped"
            );
            state = self.append(&state, clip).with_context(|| {
                format!("{i} prior uploads verified; no playlist write attempted")
            })?;
            saved.push(&clip.movie.unique_id);
        }
        if replace {
            ensure!(self.read()? == state, "state changed before playlist write");
            let ack = self.api.write("playlist", &serde_json::to_vec(&desired)?);
            state.playlist = desired;
            let observed = self.read();
            if let Err(e) = ack {
                let matched = observed.as_ref().is_ok_and(|s| s == &state);
                return Err(e.context(format!("playlist acknowledgment failed; desired state observed={matched}; inspect before retry")));
            }
            ensure!(
                observed.context("cannot verify playlist; inspect before retry")? == state,
                "playlist readback mismatch; inspect backup, no automatic rollback"
            );
        }
        Ok(
            json!({"ok":true,"verified_uploads":saved,"playlist_replaced":replace,"available_frames":state.inventory.available_frames,"mode":state.mode,"backup":backup,"playback_verified":false}),
        )
    }
}
/// Without approval the only POSTs are authentication. Never switch modes.
pub fn online(bundle: &Bundle, config: &[u8], approval: Option<Approval<'_>>) -> Result<Value> {
    let pin = Target::parse(config, bundle.map.leds())?;
    let playlist_uid = pin
        .playlist
        .as_deref()
        .context("library storage requires an explicit playlist pin")?;
    let mut lease = Lease::acquire(&pin)?;
    if approval.is_none() {
        lease.clear()?;
    }
    let token = AtomicU64::new(0);
    let mut auth = Default::default();
    let mut session = Session {
        api: Control::new(&pin, &token, &mut auth),
        pin: &pin,
        playlist_uid,
        bundle,
    };
    // Login may disrupt another client. Check identity and storage first.
    session.movie_slots()?;
    session.api.login()?;
    let state = session.read()?;
    let mut plan = bundle.plan(&state, Some(config))?;
    match approval {
        None => {
            if let Some(binding) = plan["binding"].as_str() {
                plan["approval"] = json!(lease.issue(binding)?);
                plan["valid_seconds"] = json!(600);
            }
            Ok(plan)
        }
        Some(a) => session.apply(state, a, &plan, &mut lease),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meowlights_core::Layout;

    #[test]
    fn storage_rejects_a_null_playlist_pin_before_acquiring_a_lease() {
        let bundle = Bundle {
            map: Layout::parse(br#"{"source":"2d","synthesized":false,"coordinates":[{"x":0,"y":0},{"x":1,"y":1}]}"#).unwrap(),
            map_hash: String::new(),
            clips: Vec::new(),
            entries: None,
        };
        let pin = br#"{"ip":"127.0.0.1","uid":"fixture","code":"TEST","fw":"test","count":2,"playlist":null,"http_port":8001,"udp_port":8002}"#;
        let error = online(&bundle, pin, None).unwrap_err();
        assert!(error.to_string().contains("explicit playlist pin"));
    }
}
