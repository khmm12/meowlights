use super::*;
use std::fs;

#[test]
fn prefetch_accepts_only_bounded_integer_durations_and_rounds_up() -> Result<()> {
    let load = |value: &str| {
        Root::parse(
            format!("version: 1\nserver: {{prefetch: {value}}}\ndevices: {{}}\n").as_bytes(),
        )
    };
    for (value, ms, fps, frames) in [
        ("50ms", 50, 1, 2),
        ("51ms", 51, 60, 4),
        ("'2s'", 2000, 30, 60),
        ("10s", 10000, 60, 600),
        ("10000ms", 10000, 1, 10),
    ] {
        let server = load(value)?.server;
        assert_eq!(server.prefetch.millis(), ms);
        assert_eq!(server.prefetch.frames(fps), frames);
    }
    let default = Root::parse(b"version: 1\ndevices: {}\n")?.server;
    assert_eq!(json!(default)["prefetch"], "2s");
    assert!(default == load("2000ms")?.server);
    for invalid in [
        "0s", "49ms", "10001ms", "11s", "4294968s", "-1s", "+2s", "1.5s", "2m", "2 s", "2000",
        "'2000'", "true", "null", "''", "[2s]",
    ] {
        assert!(load(invalid).is_err(), "accepted {invalid}");
    }
    Ok(())
}

#[test]
fn external_rt_requires_one_playlist_and_exclusive_policy() {
    let load = |fields: &str| {
        Root::parse(format!("version: 1\ndevices:\n  fir: {{uid: test1, {fields}}}\n").as_bytes())
    };
    assert!(load("follow_rt: true").is_err());
    assert!(load("playlist: show, follow_playlist: true, follow_rt: true").is_err());
    assert!(load("playlist: show, follow_rt: true").is_ok());
}

fn sample(root: &Path) -> Result<std::path::PathBuf> {
    let path = root.join("meowlights.yaml");
    fs::create_dir(root.join("playlists"))?;
    fs::create_dir(root.join("effects"))?;
    fs::write(
        root.join("effects/ice.lua"),
        "return function() return 1,2,3,4 end",
    )?;
    for id in ["show", "other"] {
        fs::write(
            root.join(format!("playlists/{id}.yaml")),
            "version: 1\nname: Snow\nscenes:\n  - effect: ice\n    duration: 1s\n",
        )?;
    }
    fs::write(
        &path,
        "version: 1\nserver: {read_only: false}\ndevices:\n  fir: {uid: test1, playlist: show}\n",
    )?;
    Ok(path)
}
fn assign(if_revision: String) -> Command {
    Command::Assign {
        id: "fir".into(),
        playlist: "other".into(),
        if_revision,
    }
}
#[test]
fn server_validation_can_prepare_long_tracks_without_relaxing_offline_limits() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = sample(tmp.path())?;
    let show = tmp.path().join("playlists/show.yaml");
    fs::write(&show, fs::read_to_string(&show)?.replace("1s", "3600s"))?;
    let config = Installation::compile(&Tree::read(&path)?)?;
    let target = Target::open(None)?;
    let track = &config.tracks["show"];
    let prepared = track.prepare(&target, config.root.server.fps, config.root.server.prefetch)?;
    assert_eq!(prepared.info["revision"], track.revision);
    assert!(prepared.info["wire_bytes"].as_u64().unwrap() > 64 << 20);
    assert!(prepared.bytes() < 1 << 20);
    config.smoke_test_unassigned(&BTreeSet::new())?;
    assert!(render(&path, "show", &target).is_err());
    assert_eq!(local(&path, Command::Get {})?["revision"], config.revision);
    assert!(check(&path).is_err());
    let original = fs::read(&path)?;
    assert!(local(&path, assign(config.revision)).is_err());
    assert_eq!(fs::read(&path)?, original);
    Ok(())
}

#[test]
fn a_competing_edit_or_revocation_keeps_the_original_file() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = sample(tmp.path())?;
    let original = fs::read(&path)?;
    let revision = Tree::read(&path)?.revision();
    let denied = transaction(
        &path,
        assign(revision.clone()),
        |_| {},
        |_, _| Ok(()),
        |_| anyhow::bail!("revoked"),
    );
    assert!(matches!(denied,Err(e) if e.to_string()=="revoked"));
    let changed = transaction(
        &path,
        assign(revision.clone()),
        |_| {},
        |_, _| {
            fs::write(
                tmp.path().join("effects/ice.lua"),
                "return function() return 10,20,30,40 end",
            )?;
            Ok(())
        },
        |_| Ok(()),
    );
    assert!(matches!(changed,Err(e) if e.to_string().contains("changed during edit")));
    assert!(local(&path, assign(revision)).is_err());
    assert_eq!(fs::read(path)?, original);
    Ok(())
}
#[test]
fn sync_requires_distinct_enrollments_and_equal_tracks() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = sample(tmp.path())?;
    let data = "version: 1\ndevices:\n  fir: {uid: a, playlist: show, sync: dance}\n  wall: {uid: b, playlist: other, sync: dance}\n";
    fs::write(&path, data)?;
    assert_eq!(local(&path, Command::Get {})?["read_only"], true);
    fs::write(&path, data.replace("uid: b", "uid: a"))?;
    assert!(local(&path, Command::Get {}).is_err());
    fs::write(&path, data)?;
    let track = tmp.path().join("playlists/show.yaml");
    fs::write(&track, fs::read_to_string(&track)?.replace("1s", "2s"))?;
    assert!(
        matches!(local(&path,Command::Get{}),Err(e) if e.to_string().contains("equal durations"))
    );
    Ok(())
}
#[cfg(unix)]
#[test]
fn post_rename_sync_error_is_not_a_conflict() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = sample(tmp.path())?;
    let installation = Installation::compile(&Tree::read(&path)?)?
        .record_sync(Err(std::io::Error::other("sync failed")));
    let reply = installation.describe(false);
    assert_eq!(reply["ok"], true);
    assert!(reply["warning"].as_str().unwrap().contains("durability"));
    Ok(())
}
#[cfg(unix)]
#[test]
fn links_cannot_silently_change_the_reviewed_assets() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = sample(tmp.path())?;
    std::os::unix::fs::symlink(&path, tmp.path().join("effects/external.lua"))?;
    assert!(Tree::read(&path).is_err());
    Ok(())
}
#[test]
fn recorded_playlist_checks_original_map_and_tracks_clip_bytes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let path = sample(root)?;
    let map = br#"{"source":"2d","synthesized":false,"coordinates":[{"x":0,"y":0},{"x":1,"y":1}]}"#;
    let target = Target::from_capture(map, false)?;
    let layout = meowlights_studio::layout_fingerprint(&target.map);
    let playlist = root.join("playlists/show.yaml");
    let yaml = format!(
        "version: 1\nlayout: '{layout}'\nscenes:\n  - recording: winter\n    fps: 2\n    duration: 1s\n  - effect: ice\n    duration: 1s\n    transition: {{type: crossfade, duration: 1s}}\n"
    );
    fs::write(&playlist, &yaml)?;
    fs::create_dir(root.join("recordings"))?;
    fs::create_dir(root.join("layouts"))?;
    let clip = root.join("recordings/winter.wrgb");
    fs::write(&clip, [40; 8])?;
    assert!(local(&path, Command::Get {}).is_err());
    fs::write(root.join(format!("layouts/{layout}.json")), map)?;
    let state = local(&path, Command::Get {})?;
    let first = render(&path, "show", &target)?;
    assert_eq!(&first.data[..8], &[40; 8]);
    assert_eq!(&first.data[240..248], &[40; 8]);
    assert!(render(&path, "show", &Target::open(None)?).is_err());
    let installation = Installation::compile(&Tree::read(&path)?)?;
    let track = &installation.tracks["show"];
    let prepare = |target: &Target| track.prepare(target, 30, Prefetch::default());
    let approved = prepare(&target)?;
    assert_eq!(approved.info["revision"], first.info["revision"]);
    assert_eq!(approved.info["source"], "local_show");
    assert!(prepare(&Target::open(None)?).is_err());
    fs::write(&clip, [50; 8])?;
    assert_ne!(
        first.info["revision"],
        render(&path, "show", &target)?.info["revision"]
    );
    assert!(local(&path, assign(state["revision"].as_str().unwrap().into())).is_err());
    fs::write(&clip, [50; 7])?;
    // The recording exists, but its frame data fails full validation.
    local(&path, Command::Get {})?;
    assert!(check(&path).is_err());
    let malformed = Installation::compile(&Tree::read(&path)?)?;
    assert!(malformed.smoke_test_unassigned(&BTreeSet::new()).is_err());
    fs::write(&clip, [50; 8])?;
    for invalid in [
        "effect: ice",
        "recording: ../winter",
        "recording: winter\n    effect: ice",
        "recording: winter\n    seed: 1",
    ] {
        fs::write(&playlist, yaml.replace("recording: winter", invalid))?;
        assert!(local(&path, Command::Get {}).is_err());
    }
    Ok(())
}

#[test]
fn xled_listeners_are_explicit_and_disjoint() {
    let parse = |addr: &str| {
        Root::parse(
            format!(
                r#"version: 1
devices:
  a: {{uid: one, xled: {{listen: "127.0.0.1:7501"}}}}
  b: {{uid: two, xled: {{listen: "{addr}"}}}}
"#
            )
            .as_bytes(),
        )
    };
    for bad in [
        "127.0.0.1:7491",
        "0.0.0.0:7491",
        "127.0.0.1:7501",
        "0.0.0.0:7501",
        "127.0.0.1:0",
        "[::1]:7501",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert!(parse("127.0.0.2:7501").is_ok());
    assert!(parse("0.0.0.0:7502").is_ok());
}
