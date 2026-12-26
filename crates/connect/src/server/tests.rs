use super::*;
use std::{fs, path::Path};

fn settings(dir: &Path) -> Settings {
    Settings {
        state: dir.into(),
        map: None,
        device: None,
        allow: vec![],
        allow_show: vec![],
        follow_playlist: false,
        fps: 12,
        metrics_dir: None,
        metrics_peer: None,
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
    assert!(Service::open(portable).is_err());

    let open = || {
        let mut cfg = settings(dir);
        cfg.allow_show.push(score.clone());
        Service::open(cfg)
    };
    let service = open()?;
    let before = service.status(auth::Role::Reader);
    let item = &before["approved"][0];
    assert_eq!(item["source"], "local_show");
    assert_eq!(item["revision"], item["score_sha256"]);
    assert_eq!(item["frames"], 12);
    assert!(service.deck.library.revisions()?.is_empty());
    assert!(!before.to_string().contains("local.lua"));
    fs::write(&asset, "return function() return 0,0,9,0 end")?;
    assert_eq!(service.status(auth::Role::Reader), before);
    let after = open()?.status(auth::Role::Reader);
    for key in ["revision", "wire_sha256"] {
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
        let Err(error) = Service::open(cfg) else {
            panic!("unexpected approval")
        };
        assert!(error.to_string().contains("--follow-playlist"));
    }
}
