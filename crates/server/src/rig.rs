//! Local installation manifest. All targets are validated and frozen before any
//! worker contacts hardware. No approval or controller path is part of the API.
use super::{Deck, Output, Player, Settings, auth, devices};
use crate::sessions::Timeline;
use anyhow::{Context, Result, ensure};
use meowlights_core::Layout;
use meowlights_protocol::valid_target;
use meowlights_studio::{DEMO, Prefetch, Project, Target, Workspace, bounded, parent};
use meowlights_twinkly::Controller;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rig {
    version: u32,
    targets: Vec<Track>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Track {
    id: Option<String>,
    map: Option<PathBuf>,
    device: Option<PathBuf>,
    #[serde(default)]
    allow: Vec<PathBuf>,
    #[serde(default)]
    allow_show: Vec<PathBuf>,
    #[serde(default)]
    follow_playlist: bool,
    sync: Option<String>,
}

fn tracks(settings: &Settings) -> Result<Vec<Track>> {
    let Some(path) = &settings.rig else {
        return Ok(vec![Track {
            id: None,
            sync: None,
            map: settings.map.clone(),
            device: settings.device.clone(),
            allow: settings.allow.clone(),
            allow_show: settings.allow_show.clone(),
            follow_playlist: settings.follow_playlist,
        }]);
    };
    ensure!(
        settings.device.is_none()
            && settings.map.is_none()
            && settings.allow.is_empty()
            && settings.allow_show.is_empty()
            && !settings.follow_playlist,
        "--rig cannot be combined with single-target options"
    );
    let mut rig: Rig = serde_json::from_slice(&bounded(path)?).context("invalid rig")?;
    ensure!(
        rig.version == 1 && (1..=32).contains(&rig.targets.len()),
        "expected rig version 1 and 1..32 targets"
    );
    let mut seen = HashSet::new();
    for track in &mut rig.targets {
        let id = track.id.as_deref().context("missing target id")?;
        ensure!(
            valid_target(id) && seen.insert(id),
            "invalid or duplicate target id"
        );
        if let Some(group) = &track.sync {
            ensure!(
                valid_target(group) && track.allow.len() + track.allow_show.len() == 1,
                "sync requires a valid group name and one approval per target"
            );
        }
        for file in track
            .map
            .iter_mut()
            .chain(&mut track.device)
            .chain(&mut track.allow)
            .chain(&mut track.allow_show)
        {
            *file = parent(path).join(&*file);
        }
    }
    Ok(rig.targets)
}

#[derive(Default)]
struct Group {
    clock: Arc<Timeline>,
    frames: Option<usize>,
    members: usize,
}

pub(super) fn load(settings: &Settings) -> Result<Vec<Output>> {
    let tracks = tracks(settings)?;
    let count = tracks
        .iter()
        .map(|t| t.allow.len() + t.allow_show.len())
        .sum::<usize>();
    ensure!(count <= 32, "approved show limit: 32 approvals");
    let mut budget = devices::BUDGET;
    let mut groups = BTreeMap::<String, Group>::new();
    let mut outputs = Vec::new();
    for track in tracks {
        let group = track
            .sync
            .as_ref()
            .map(|name| groups.entry(name.clone()).or_default());
        let output = track.freeze(&settings.state, settings.fps, &mut budget, group)?;
        outputs.push(output);
    }
    ensure!(
        groups.values().all(|g| g.members >= 2),
        "each sync group needs at least two targets"
    );
    Controller::validate_set(outputs.iter().filter_map(|o| {
        o.deck
            .device
            .as_deref()
            .map(|pin| (pin, o.deck.library.target.map.leds()))
    }))?;
    Ok(outputs)
}

impl Track {
    fn freeze(
        self,
        state: &Path,
        fps: u32,
        budget: &mut usize,
        group: Option<&mut Group>,
    ) -> Result<Output> {
        let Self {
            id,
            map,
            device,
            allow,
            allow_show,
            follow_playlist,
            sync,
        } = self;
        ensure!(
            !follow_playlist || (device.is_some() && allow.is_empty() && allow_show.len() == 1),
            "--follow-playlist requires a device, exactly one --allow-show and no --allow"
        );
        let count = allow.len() + allow_show.len();
        let bytes = match map {
            Some(p) => bounded(&p)?,
            None => DEMO.to_vec(),
        };
        let geometry = Layout::geometry_only(&bytes)?;
        let simulated = bytes == DEMO;
        ensure!(
            device.is_none() || (!simulated && count > 0),
            "device requires a saved map and at least one approved show"
        );
        let target = Target::from_capture(&geometry, simulated)?;
        let library = Workspace::open(&state.join("library"), target)?;
        let mut approved = BTreeMap::new();
        // File paths come only from the local CLI or a trusted rig. In particular,
        // never retry a malformed portable project as a filesystem score.
        let prefetch = Prefetch::default();
        let projects = allow
            .iter()
            .map(|file| Project::parse(&bounded(file)?)?.prepare(&library.target, fps, prefetch));
        let shows = allow_show
            .iter()
            .map(|file| library.target.prepare_local_show(file, fps, prefetch));
        for prepared in projects.chain(shows) {
            let prepared = prepared?;
            *budget = budget
                .checked_sub(prepared.bytes())
                .context("approved show limit: 128 MiB of assets and frame buffers")?;
            // Approval is not publication. Only an explicit push stores source.
            let revision = prepared.info["revision"]
                .as_str()
                .context("missing revision")?;
            approved.insert(revision.to_owned(), prepared);
        }
        let device = device.as_deref().map(bounded).transpose()?;
        let clock = if let Some(group) = group {
            let cycle = approved.values().next().context("missing sync track")?;
            let frames = cycle.frames;
            ensure!(
                *group.frames.get_or_insert(frames) == frames,
                "sync tracks must have equal durations"
            );
            group.members += 1;
            Some(group.clock.clone())
        } else {
            None
        };
        let deck = Arc::new(Deck {
            sync: clock,
            follow: follow_playlist.then_some(meowlights_config::Follow::Playlist),
            library,
            approved,
            device,
            instance: auth::random()?,
        });
        Ok(Output {
            id,
            sync,
            geometry,
            deck,
            player: Mutex::new(Player::default()),
        })
    }
}
