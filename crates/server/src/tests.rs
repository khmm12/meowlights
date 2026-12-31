use super::*;
use axum::http::StatusCode as Code;
use std::{fs, path::Path};

pub(super) fn settings(dir: &Path) -> Settings {
    Settings {
        state: dir.into(),
        rig: None,
        map: None,
        device: None,
        allow: vec![],
        allow_show: vec![],
        follow_playlist: false,
        fps: 12,
        metrics: false,
    }
}

#[test]
fn file_approval_freezes_assets_but_never_publishes_them() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let score = dir.join("score.json");
    fs::write(&score, r#"{"scenes":[{"file":"local.lua","seconds":1}]}"#)?;
    let asset = dir.join("local.lua");
    fs::write(&asset, "return function() return 7,3,1,0 end")?;
    let mut portable = settings(dir);
    portable.allow.push(score.clone());
    assert!(Service::open(portable, Arc::default(), None).is_err());

    let open = || {
        let mut cfg = settings(dir);
        cfg.allow_show.push(score.clone());
        Service::open(cfg, Arc::default(), None)
    };
    let service = open()?;
    let before = service.status(Role::Reader);
    let item = &before["approved"][0];
    assert_eq!(item["source"], "local_show");
    assert_eq!(item["revision"], item["score_sha256"]);
    assert_eq!(item["frames"], 12);
    assert!(service.library.revisions()?.is_empty());
    assert!(!before.to_string().contains("local.lua"));
    fs::write(&asset, "return function() return 0,0,9,0 end")?;
    assert_eq!(service.status(Role::Reader), before);
    let after = open()?.status(Role::Reader);
    assert_eq!(item["streaming"], true);
    assert_eq!(item["prefetch_frames"], 24);
    assert!(item.get("wire_sha256").is_none());
    let prepared = &service.outputs[0].deck.approved[item["revision"].as_str().unwrap()];
    let map = &service.outputs[0].deck.target.renderable()?.map;
    let mut frame = vec![0; map.leds() * 4];
    prepared
        .snapshot
        .cursor(map, prepared.fps)?
        .render_into(0, &mut frame)?;
    assert_eq!(&frame[..4], &[0, 7, 3, 1]);
    for key in ["revision", "score_sha256"] {
        assert_ne!(item[key], after["approved"][0][key]);
    }
    Ok(())
}

#[test]
fn follow_rejects_ambiguous_policy_before_opening_inputs() {
    for (projects, shows, device) in [(0, 0, true), (0, 2, true), (1, 1, true), (0, 1, false)] {
        let mut cfg = settings(Path::new("unused"));
        cfg.follow_playlist = true;
        cfg.device = device.then(|| "unused".into());
        cfg.allow = vec!["unused".into(); projects];
        cfg.allow_show = vec!["unused".into(); shows];
        let Err(error) = Service::open(cfg, Arc::default(), None) else {
            panic!("unexpected approval")
        };
        assert!(error.to_string().contains("--follow-playlist"));
    }
}
fn rig(dir: &Path, targets: Value) -> Result<Service> {
    let file = dir.join("rig.json");
    fs::write(&file, json!({"version":1,"targets":targets}).to_string())?;
    let mut cfg = settings(dir);
    cfg.rig = Some(file);
    Service::open(cfg, Arc::default(), None)
}

#[test]
fn rig_requires_explicit_distinct_metric_safe_names() {
    let tmp = tempfile::tempdir().unwrap();
    for targets in [
        json!([]),
        json!([{}]),
        json!([{"id":"a"},{"id":"a"}]),
        json!([{"id":"a","allow_shows":[]}]),
        json!([{"id":"a","sync":"winter"}]),
        json!(
            (0..33)
                .map(|i| json!({"id":format!("a{i}")}))
                .collect::<Vec<_>>()
        ),
    ] {
        assert!(rig(tmp.path(), targets).is_err());
    }
    for bad in [
        "",
        "_",
        "A",
        "a/b",
        "a\n",
        "0",
        "..",
        "a\"",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ] {
        assert!(rig(tmp.path(), json!([{"id":bad}])).is_err());
    }
}

#[test]
fn plaintext_listener_denies_lights_even_if_disk_identity_has_tls() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let state = tmp.path().join("state");
    auth::init(&state, "127.0.0.1:7491".parse()?, None, true)?;
    let invite = tmp.path().join("invite");
    auth::invite_lights(&state, vec!["fixture".into()], &invite)?;
    let cred: meowlights_protocol::Credential = serde_json::from_slice(&fs::read(invite)?)?;
    let bearer = |token: &str| format!("Bearer {}.{token}", cred.id);
    let svc = Service::open(settings(&state), Arc::default(), None)?;
    let pair = bearer(&cred.token);
    assert!(matches!(
        svc.dispatch(None, "pair", &pair, b"{}"),
        Err(Code::UNAUTHORIZED)
    ));
    assert!(!state.join("grants").join(&cred.id).exists());
    let grant = auth::redeem(&state, &pair, true)?;
    let auth = bearer(grant["token"].as_str().unwrap());
    assert!(matches!(
        svc.dispatch(None, "lights", &auth, b"{}"),
        Err(Code::UNAUTHORIZED)
    ));
    Ok(())
}

#[test]
fn shutdown_rejects_play_even_when_monitor_skipped_busy_output() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let state = tmp.path().join("state");
    auth::init(&state, "127.0.0.1:7491".parse()?, None, false)?;
    let invite = tmp.path().join("invite");
    auth::invite(&state, Role::Operator, &invite)?;
    let cred: meowlights_protocol::Credential = serde_json::from_slice(&fs::read(invite)?)?;
    let bearer = |token: &str| format!("Bearer {}.{token}", cred.id);
    let grant = auth::redeem(&state, &bearer(&cred.token), false)?;
    let auth = bearer(grant["token"].as_str().unwrap());
    fs::write(state.join("a.lua"), "return function() return 7,3,1,0 end")?;
    fs::write(
        state.join("score.json"),
        r#"{"scenes":[{"file":"a.lua","seconds":1}]}"#,
    )?;
    let svc = rig(
        &state,
        json!([{"id":"a","allow_show":["score.json"]},{"id":"b"}]),
    )?;
    let output = &svc.outputs[0];
    let play = json!({"revision":output.deck.approved.keys().next().unwrap(),"instance":output.deck.instance});
    // Reproduce the ordering after a slow stop releases the player mutex.
    let busy = output.player.lock().unwrap();
    svc.monitor(true);
    drop(busy);
    assert_eq!(
        svc.dispatch(Some("a"), "play", &auth, &serde_json::to_vec(&play)?),
        Err(Code::CONFLICT)
    );
    assert_eq!(output.status(Role::Operator)["state"], "idle");
    svc.close()
}

#[test]
fn clocks_only_shared_within_compatible_groups() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    fs::write(
        dir.join("effect.lua"),
        "return function() return 7,3,1,0 end",
    )?;
    for seconds in [1, 2] {
        let score = json!({"scenes":[{"file":"effect.lua","seconds":seconds}]});
        fs::write(dir.join(format!("{seconds}.json")), score.to_string())?;
    }
    let a = json!({"id":"a", "sync":"room", "allow_show":["1.json"]});
    let b = json!({"id":"b", "sync":"room", "allow_show":["1.json"]});
    assert!(rig(dir, json!([a])).is_err());
    let mut longer = b.clone();
    longer["allow_show"] = json!(["2.json"]);
    assert!(rig(dir, json!([a, longer])).is_err());
    let svc = rig(dir, json!([a,b,{"id":"desk","allow_show":["2.json"]}]))?;
    let outputs = &svc.outputs;
    assert!(Arc::ptr_eq(
        outputs[0].deck.sync.as_ref().unwrap(),
        outputs[1].deck.sync.as_ref().unwrap()
    ));
    assert!(outputs[2].deck.sync.is_none());
    let report = svc.status(Role::Reader);
    assert_ne!(
        report["targets"][0]["instance"],
        report["targets"][1]["instance"]
    );
    assert!(svc.output(None).is_none());
    assert!(svc.output(Some("unknown")).is_none());
    let text = svc.metrics()?;
    assert_eq!(text.matches("# TYPE meowlights_playing gauge").count(), 1);
    assert_eq!(text.matches("meowlights_playing{target=").count(), 3);
    assert_eq!(text.matches("meowlights_library_revisions 0").count(), 1);
    Ok(())
}
#[test]
fn managed_server_has_no_default_device_and_refuses_remote_paths() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let svc = Service::open(
        settings(tmp.path()),
        Arc::default(),
        Some(managed::Managed::new(Default::default())),
    )?;
    assert!(svc.outputs.is_empty());
    assert!(svc.output(None).is_none());
    assert_eq!(svc.status(Role::Reader)["targets"], json!([]));
    for req in [
        json!({"action":"assign","id":"fir","revision":"x","follow_playlist":false,"path":"not-allowed"}),
        json!({"action":"add","selector":"test","id":"fir","address":"127.0.0.1"}),
        json!({"action":"discover","address":"127.0.0.1"}),
    ] {
        assert!(
            http::parse::<meowlights_protocol::DeviceCommand>(&serde_json::to_vec(&req)?).is_err()
        );
    }
    svc.close()
}
