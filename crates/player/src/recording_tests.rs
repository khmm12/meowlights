use super::*;
use serde_json::{Value, json};

// Reference digests from the original Go renderer on synthetic maps.
const LAYOUT: &str = "df19d2b97aaaa58e7e24516735bb516005a22abeda6bf3ae4a91c1950664d2a4";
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
fn go_layout_fingerprints() {
    assert_eq!(layout_fingerprint(&map()), LAYOUT);
    // Include both fixed-point and exponential float32 representations.
    let small = Layout::parse(
        br#"{
        "source":"2d","synthesized":false,
        "coordinates":[{"x":1,"y":1},{"x":0,"y":0},{"x":0.50000005,"y":0.000001}]
    }"#,
    )
    .unwrap();
    assert_eq!(
        layout_fingerprint(&small),
        "4408908fbc5ca9816ec04ce981de1e9dd1986b99d9b84a483dbc9e6b2a8031f1"
    );
    let spruce = Layout::parse(include_bytes!("../../../examples/spruce.json")).unwrap();
    assert_eq!(
        layout_fingerprint(&spruce),
        "27f7a8fa2bea6942c285d270eed32dcf5bd05102ded210f8359bde1133b5d6b6"
    );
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
