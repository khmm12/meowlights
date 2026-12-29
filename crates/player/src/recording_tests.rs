use super::*;
use serde_json::{Value, json};

// Binary layout v1: two normalized sites, three physical addresses.
const LAYOUT: &str = "84c46acc894e25e3ba43f48680e8f2051f40c7e1fc91f3c4ba080f4bf34f5377";
fn map() -> Layout {
    Layout::parse(
        br#"{
        "source":"2d","synthesized":false,
        "coordinates":[{"x":1,"y":1},{"x":0,"y":0},{"x":1,"y":1}]
    }"#,
    )
    .unwrap()
}
fn scene() -> Value {
    json!({"file":"clip.wrgb","seconds":1,"fps":2,"layout":LAYOUT})
}
fn recording(scene: Value, bytes: &[u8]) -> Result<Snapshot> {
    let raw = serde_json::to_vec(&json!({"scenes":[scene]}))?;
    Snapshot::resolve(&raw, |_, _| Ok(bytes.to_vec()))
}
#[test]
fn binary_layout_fingerprint_is_stable_and_wire_specific() {
    assert_eq!(layout_fingerprint(&map()), LAYOUT);
    let scaled = Layout::parse(br#"{"source":"2d","synthesized":false,"coordinates":[{"x":9,"y":8},{"x":2,"y":2},{"x":9,"y":8}]}"#).unwrap();
    assert_eq!(layout_fingerprint(&scaled), LAYOUT);
    let remapped = Layout::parse(br#"{"source":"2d","synthesized":false,"coordinates":[{"x":0,"y":0},{"x":1,"y":1},{"x":1,"y":1}]}"#).unwrap();
    assert_ne!(layout_fingerprint(&remapped), LAYOUT);
}
#[test]
fn layout_binds_the_exact_coordinates_seen_by_masks() {
    // Two nearby positions round to the same X, but retain distinct U values.
    let layout = |x: f64| {
        Layout::parse(
            &serde_json::to_vec(&json!({"source":"2d","synthesized":false,
        "coordinates":[{"x":0,"y":0},{"x":x,"y":0.5},{"x":1,"y":1}]}))
            .unwrap(),
        )
        .unwrap()
    };
    let (a, b) = (layout(0.), layout(1e-9));
    assert_eq!(&a.sites()[1][..3], &b.sites()[1][..3]);
    assert_ne!(a.sites()[1][3], b.sites()[1][3]);
    assert_ne!(layout_fingerprint(&a), layout_fingerprint(&b));
}
#[test]
fn interpolates_wire_channels_and_wraps() {
    let bytes = [
        1, 2, 3, 4, 10, 20, 30, 40, 1, 2, 3, 4, 4, 5, 6, 7, 40, 50, 60, 70, 4, 5, 6, 7,
    ];
    let c = recording(scene(), &bytes)
        .unwrap()
        .compile(&map(), 4)
        .unwrap();
    assert_eq!(c.frame(0), &bytes[..12]);
    assert_eq!(c.frame(1), &[3, 4, 5, 6, 25, 35, 45, 55, 3, 4, 5, 6]);
    assert_eq!(c.frame(2), &bytes[12..]);
    assert_eq!(c.frame(3), c.frame(1));
}
#[test]
fn resamples_at_nanosecond_precision() {
    let mut clip = scene();
    clip["fps"] = json!(60);
    let bytes = [[242; 12], [0; 12]].concat();
    let c = recording(clip, &bytes)
        .unwrap()
        .compile(&map(), 59)
        .unwrap();
    // Truncating the timestamp to microseconds would round down to 20.
    assert_eq!(c.frame(5), &[21; 12]);
}
#[test]
fn mixed_show_continues_recording_tail_through_wrap() {
    let effect = json!({"file":"a.lua","seconds":1});
    let raw = serde_json::to_vec(&json!({"fade_ms":500,"scenes":[effect,scene()]})).unwrap();
    let snapshot = Snapshot::resolve(&raw, |name, _| {
        Ok(if name == Path::new("a.lua") {
            b"return function() return 100,100,100,100 end".to_vec()
        } else {
            [[0; 12], [40; 12], [80; 12]].concat()
        })
    })
    .unwrap();
    let c = snapshot.compile(&map(), 4).unwrap();
    for (i, v) in [80, 70, 100, 100, 100, 60, 40, 60, 80]
        .into_iter()
        .enumerate()
    {
        assert_eq!(c.frame(i as u64), &[v; 12]);
    }
}
#[test]
fn rejects_missing_or_misplaced_recording_fields() {
    for seed in ["iteration", "session"] {
        let mut clip = scene();
        clip["seed"] = json!(seed);
        assert!(recording(clip, &[0; 12]).is_err());
    }
    for field in ["fps", "layout"] {
        let mut clip = scene();
        clip.as_object_mut().unwrap().remove(field);
        assert!(recording(clip.clone(), &[0; 12]).is_err());
        clip["file"] = json!("a.lua");
        assert!(recording(clip, &[0; 12]).is_err());
    }
    for fps in [0, 241] {
        let mut clip = scene();
        clip["fps"] = json!(fps);
        assert!(recording(clip, &[0; 12]).is_err());
    }
}
#[test]
fn rejects_wrong_layout_partial_frames_and_conflicting_duplicates() {
    let mut clip = scene();
    clip["layout"] = json!("0".repeat(64));
    assert!(
        recording(clip, &[0; 12])
            .unwrap()
            .compile(&map(), 1)
            .is_err()
    );
    let mut conflict = [0; 24];
    conflict[23] = 1;
    for bytes in [&[][..], &[0; 13], &conflict] {
        assert!(
            recording(scene(), bytes)
                .unwrap()
                .compile(&map(), 1)
                .is_err()
        );
    }
}
#[test]
fn portable_scores_stay_strict_and_canonical() {
    assert!(serde_json::from_value::<Score>(json!({"scenes":[scene()]})).is_err());
    let clip = serde_json::from_str(r#"{"scenes":[{"file":"clip.wrgb","seconds":1}]}"#).unwrap();
    assert!(Snapshot::from_assets(&clip, &[("clip.wrgb".into(), vec![0; 12])].into()).is_err());
    let score = serde_json::from_str(r#"{"scenes":[{"file":"a.lua","seconds":1}]}"#).unwrap();
    let assets = [(
        "a.lua".into(),
        b"return function() return 1,2,3,4 end".to_vec(),
    )]
    .into();
    let c = Snapshot::from_assets(&score, &assets)
        .unwrap()
        .compile(&map(), 1)
        .unwrap();
    assert_eq!(
        c.fingerprint(),
        "197ba87e62c961d6c5620421e4e1b03336ddd334a70deddc4483630ebdab7324"
    );
}
