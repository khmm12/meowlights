use super::*;
use serde_json::{Value, json};

fn map() -> Layout {
    Layout::parse(br#"{"source":"2d","synthesized":false,"coordinates":[{"x":0,"y":0},{"x":1,"y":1},{"x":0,"y":0}]}"#).unwrap()
}

fn snapshot(score: Value, assets: &[(&str, &[u8])]) -> Snapshot {
    let assets = assets
        .iter()
        .map(|&(name, data)| (name.to_owned(), data.to_vec()))
        .collect();
    Snapshot::from_local_assets(&serde_json::to_vec(&score).unwrap(), &assets).unwrap()
}

#[test]
fn score_seeds_require_an_integer_or_exact_mode() {
    for seed in [
        json!("7"),
        json!(null),
        json!(true),
        json!(-1),
        json!(4294967296u64),
        json!(1.5),
        json!("random"),
        json!({"session": null}),
    ] {
        let raw = json!({"scenes":[{"file":"a.lua","seconds":1,"seed":seed}]});
        assert!(
            serde_json::from_value::<Score>(raw.clone()).is_err(),
            "{seed}"
        );
        assert!(serde_json::from_value::<FileScore>(raw).is_err(), "{seed}");
    }
}

// Encode all four bytes so comparisons observe the exact seed seen by Lua.
const SEED: &[u8] = b"return function(x,y,z,u,t,s) return (s>>16)&255,(s>>8)&255,s&255,s>>24 end";

#[test]
fn seed_scope_is_independent_of_rate_and_render_history() {
    let map = map();
    let s = snapshot(
        json!({"scenes":[
            {"file":"a.lua","seconds":1,"seed":42},
            {"file":"a.lua","seconds":1,"seed":"session"},
            {"file":"a.lua","seconds":1,"seed":"session"},
            {"file":"a.lua","seconds":1,"seed":"iteration"}
        ]}),
        &[("a.lua", SEED)],
    );
    let sample = |root, second: u64| {
        let mut frame = [0; 12];
        s.cursor_with_seed(&map, 45, root)
            .unwrap()
            .render_into(second * 45, &mut frame)
            .unwrap();
        frame
    };
    assert_eq!(&sample(17, 0)[..4], &42u32.to_be_bytes());
    assert_eq!(sample(17, 0), sample(18, 4));
    assert_ne!(sample(17, 1), sample(17, 2));
    assert_eq!(sample(17, 1), sample(17, 5));
    assert_ne!(sample(17, 1), sample(18, 1));
    assert_ne!(sample(17, 3), sample(18, 3));
    assert_ne!(sample(17, 3), sample(17, 7));
    assert_ne!(sample(17, 3), sample(17, 3 + (4u64 << 32)));
    let mut live = s.cursor_with_seed(&map, 30, 17).unwrap().streaming();
    let mut frame = [0; 12];
    for slot in (0..240).chain([301, 810, 1050]) {
        live.render_into(slot, &mut frame, |_, e| panic!("{e}"))
            .unwrap();
        assert_eq!(frame, sample(17, slot / 30));
    }
}

#[test]
fn iteration_wrap_uses_previous_tail_even_on_a_seek() {
    let map = map();
    let s = snapshot(
        json!({"fade_ms":500,"scenes":[
            {"file":"a.lua","seconds":1,"seed":"iteration"},
            {"file":"a.lua","seconds":1,"seed":"iteration"}
        ]}),
        &[("a.lua", SEED)],
    );
    let cycle = s.compile(&map, 4).unwrap();
    let mut cursor = s.cursor(&map, 4).unwrap();
    let mut frames = [[0; 12]; 24];
    for (slot, frame) in frames.iter_mut().enumerate() {
        cursor.render_into(slot as u64, frame).unwrap();
        if slot < 8 {
            assert_eq!(frame, cycle.frame(slot as u64));
        }
    }
    assert_eq!(frames[0], frames[7]);
    assert_ne!(frames[7], frames[15]);
    for slot in [4, 8, 12, 16, 20] {
        assert_eq!(frames[slot], frames[slot - 1]);
        for k in [slot, slot + 1] {
            let mut seek = [0; 12];
            s.cursor(&map, 4)
                .unwrap()
                .render_into(k as u64, &mut seek)
                .unwrap();
            assert_eq!(seek, frames[k]);
        }
    }
}

#[test]
fn mixed_stream_matches_offline_across_wraps_and_discontinuities() {
    let map = map();
    let clip = [[16; 12], [32; 12], [64; 12]].concat();
    let s = snapshot(
        json!({"fade_ms":750,"scenes":[
            {"file":"a.lua","seconds":2,"seed":7,"transition":{"file":"mask.lua","feather":0.5}},
            {"file":"clip.wrgb","seconds":1,"fps":60,"layout":layout_fingerprint(&map)},
            {"file":"b.lua","seconds":1,"seed":19,"transition":{"file":"fade.shader.lua"}},
            {"file":"a.lua","seconds":1,"fade_ms":0}
        ]}),
        &[
            (
                "a.lua",
                b"return function(x,y,z,u,t,seed) return 20*t+seed,10,20,30 end",
            ),
            (
                "b.lua",
                b"return function(x,y,z,u,t,seed) return 100+20*t+seed,50,60,70 end",
            ),
            ("mask.lua", b"return function(x,y) return y end"),
            (
                "fade.shader.lua",
                b"return function(x,y,z,u,p,from,to) return from.r,to.r,p*80,50 end",
            ),
            ("clip.wrgb", &clip),
        ],
    );
    let fps = 59;
    s.smoke_test(&map, fps).unwrap();
    let c = s.compile(&map, fps).unwrap();
    let mut cursor = s.cursor(&map, fps).unwrap();
    let mut frame = [0; 12];
    let n = c.frames() as u64;
    for slot in (0..n * 3).chain([n * 77 + 3, n * 9 + 119, 3 * 59 + 5, 0, u64::MAX]) {
        cursor.render_into(slot, &mut frame).unwrap();
        assert_eq!(frame, c.frame(slot), "slot {slot}");
    }
    assert_eq!(s.seconds(), 5);
    assert_eq!(s.scene_count(), 4);
    for (slot, next) in [(0, 118), (117, 118), (118, 177), (294, 295), (295, 413)] {
        assert_eq!(s.next_scene_slot(slot, fps), next);
    }
    let cloned = s.clone();
    assert!(Arc::ptr_eq(&s.data, &cloned.data));
    assert_eq!(s.fingerprint(), cloned.fingerprint());
    assert_eq!(s.asset_bytes(), cloned.asset_bytes());
    assert!(s.asset_bytes() > clip.len());
}

#[test]
fn sequential_state_lives_through_fades_but_seek_does_not_replay() {
    let stateful = b"local n=0; return function() n=n+1; return n,0,0,0 end";
    let map = map();
    let s = snapshot(
        json!({"fade_ms":750,"scenes":[{"file":"a.lua","seconds":1},{"file":"b.lua","seconds":1}]}),
        &[("a.lua", stateful), ("b.lua", stateful)],
    );
    let c = s.compile(&map, 4).unwrap();
    let mut cursor = s.cursor(&map, 4).unwrap();
    let mut frame = [0; 12];
    for slot in 0..24 {
        cursor.render_into(slot, &mut frame).unwrap();
        // A fresh wrap seeks directly to the outgoing tail; subsequent wraps
        // carry the actual last scene VM from its dwell.
        if slot >= 4 {
            assert_eq!(frame, c.frame(slot), "slot {slot}");
        }
        if slot == 0 {
            assert_eq!(frame[1], 1);
            assert_eq!(c.frame(slot)[1], 9);
        }
    }
    cursor.render_into(7, &mut frame).unwrap();
    assert_eq!(frame[1], 1);
    cursor.render_into(8, &mut frame).unwrap();
    assert_eq!(frame[1], 3);
}

#[test]
fn smoke_is_bounded_and_stream_can_exceed_offline_byte_limit() {
    let map = Layout::parse(include_bytes!("../../../examples/spruce.json")).unwrap();
    let s = snapshot(
        json!({"fade_ms":1000,"scenes":[
            {"file":"a.lua","seconds":1,"fade_ms":0},
            {"file":"b.lua","seconds":3599}
        ]}),
        &[
            ("a.lua", b"return function() return 20,0,0,0 end"),
            (
                "b.lua",
                b"return function(x,y,z,u,t) if t==2 then return nil end return 50,0,0,0 end",
            ),
        ],
    );
    assert!(matches!(s.compile(&map, 60), Err(e) if e.to_string().contains("64 MiB")));
    s.smoke_test(&map, 60).unwrap();
    let mut cursor = s.cursor(&map, 60).unwrap();
    let mut frame = vec![0; map.leds() * 4];
    cursor.render_into(60 * 3599, &mut frame).unwrap();
    assert_eq!(frame[1], 50);
    assert!(cursor.render_into(180, &mut frame).is_err());
    assert!(cursor.render_into(0, &mut frame[1..]).is_err());
    assert!(s.cursor(&map, 0).is_err());
    assert!(s.smoke_test(&map, 61).is_err());

    let too_long = snapshot(
        json!({"scenes":[{"file":"a.lua","seconds":3600}, {"file":"a.lua","seconds":1}]}),
        &[("a.lua", b"return function() return 20,0,0,0 end")],
    );
    assert!(matches!(too_long.cursor(&map, 1), Err(e) if e.to_string().contains("1 hour")));
}

#[test]
fn smoke_checks_middle_and_end_without_rendering_every_frame() {
    for bad in ["5", "9.75"] {
        let lua = format!(
            "return function(x,y,z,u,t) if t=={bad} then error('bad') end return 1,2,3,4 end"
        );
        let s = snapshot(
            json!({"scenes":[{"file":"a.lua","seconds":10}]}),
            &[("a.lua", lua.as_bytes())],
        );
        assert!(s.smoke_test(&map(), 4).is_err());
    }
}

#[test]
fn failed_tail_can_be_cut_for_the_whole_dwell() {
    let map = map();
    let s = snapshot(
        json!({"fade_ms":1000,"scenes":[
            {"file":"a.lua","seconds":1,"fade_ms":0}, {"file":"b.lua","seconds":1}
        ]}),
        &[
            (
                "a.lua",
                b"return function(x,y,z,u,t) if t>=1 then return nil end return 20,0,0,0 end",
            ),
            (
                "b.lua",
                b"local n=0; return function() n=n+1; return 100+n,0,0,0 end",
            ),
        ],
    );
    assert!(s.smoke_test(&map, 4).is_err());
    let mut cursor = s.cursor(&map, 4).unwrap();
    let mut frame = [0; 12];
    assert!(cursor.render_into(4, &mut frame).is_err());
    cursor.render_cut_into(4, &mut frame).unwrap();
    assert_eq!(frame[1], 101);
    cursor.render_into(5, &mut frame).unwrap();
    assert_eq!(frame[1], 103);
    cursor.render_into(7, &mut frame).unwrap();
    assert_eq!(frame[1], 101);
    cursor.render_into(8, &mut frame).unwrap();
    assert!(cursor.render_into(12, &mut frame).is_err());

    let mut live = s.cursor(&map, 4).unwrap().streaming();
    let mut errors = vec![];
    for (slot, red) in [(4, 101), (5, 103), (7, 101), (8, 20), (12, 101)] {
        live.render_into(slot, &mut frame, |sample, _| {
            errors.push(sample);
            Ok(())
        })
        .unwrap();
        assert_eq!(frame[1], red);
    }
    assert_eq!(errors, [4, 12]);
}

#[test]
fn initial_wrap_samples_only_the_requested_tail_time() {
    let map = map();
    let s = snapshot(
        json!({"fade_ms":500,"scenes":[
            {"file":"a.lua","seconds":1}, {"file":"b.lua","seconds":3599,"fade_ms":0}
        ]}),
        &[
            ("a.lua", b"return function() return 20,0,0,0 end"),
            (
                "b.lua",
                b"return function(x,y,z,u,t) if t<3599 then return nil end return 50,0,0,0 end",
            ),
        ],
    );
    let mut cursor = s.cursor(&map, 60).unwrap();
    let mut frame = [0; 12];
    cursor.render_into(0, &mut frame).unwrap();
    assert_eq!(frame[1], 50);
    cursor.render_into(60 * 3600 + 1, &mut frame).unwrap();
    assert!(frame[1] > 45);
}

#[test]
fn smoke_checks_shader_interior_and_recording_past_sampled_frames() {
    let m = map();
    let shader = snapshot(
        json!({"fade_ms":750,"scenes":[
            {"file":"a.lua","seconds":1},
            {"file":"a.lua","seconds":1,"transition":{"file":"broken.shader.lua"}}
        ]}),
        &[
            ("a.lua", b"return function() return 20,0,0,0 end"),
            ("broken.shader.lua", b"return function() return nil end"),
        ],
    );
    assert!(matches!(shader.smoke_test(&m, 4), Err(e)
        if format!("{e:#}").contains("scenes[1].transition frame 1")));
    // At 1 fps this transition has only its guest-free endpoint.
    shader.smoke_test(&m, 1).unwrap();

    let mut clip = vec![0; 12 * 20];
    *clip.last_mut().unwrap() = 1;
    let score = json!({"scenes":[{"file":"clip.wrgb","seconds":2,"fps":10,
        "layout":layout_fingerprint(&m)}]});
    let recording = snapshot(score, &[("clip.wrgb", &clip)]);
    assert!(matches!(recording.smoke_test(&m, 60), Err(e)
        if format!("{e:#}").contains("conflicting recorded colors")));
}

#[test]
fn shader_state_advances_only_on_consecutive_interior_frames() {
    let m = map();
    let s = snapshot(
        json!({"fade_ms":1000,"scenes":[
            {"file":"a.lua","seconds":1,"transition":{"file":"state.shader.lua"}},
            {"file":"a.lua","seconds":1,"transition":{"file":"state.shader.lua"}}
        ]}),
        &[
            ("a.lua", b"return function() return 20,0,0,0 end"),
            (
                "state.shader.lua",
                b"local n=0; return function() n=n+1; return n,0,0,0 end",
            ),
        ],
    );
    let c = s.compile(&m, 4).unwrap();
    let mut cursor = s.cursor(&m, 4).unwrap();
    let mut frame = [0; 12];
    for slot in 0..16 {
        cursor.render_into(slot, &mut frame).unwrap();
        assert_eq!(frame, c.frame(slot), "slot {slot}");
    }
    cursor.render_into(7, &mut frame).unwrap();
    assert_eq!(frame[1], 1);
    assert_eq!(c.frame(7)[1], 5);
}

#[test]
fn live_recovery_skips_two_scenes_across_wrap_without_shifting_the_clock() {
    let m = map();
    let s = snapshot(
        json!({"scenes":[
            {"file":"good.lua","seconds":1},
            {"file":"bad.lua","seconds":2},
            {"file":"bad.lua","seconds":1}
        ]}),
        &[
            (
                "good.lua",
                b"return function(x,y,z,u,t) return 20+t*4,0,0,0 end",
            ),
            ("bad.lua", b"return function() return nil end"),
        ],
    );
    let mut live = s.cursor(&m, 4).unwrap().streaming();
    let mut frame = [0; 12];
    let mut errors = vec![];
    for (slot, red) in [
        (0, 20),
        (5, 20),
        (6, 21),
        (10, 21),
        (12, 20),
        (15, 23),
        (16, 20),
        (20, 20),
        (37, 20),
    ] {
        live.render_into(slot, &mut frame, |sample, _| {
            errors.push(sample);
            Ok(())
        })
        .unwrap();
        assert_eq!(frame[1], red, "slot {slot}");
    }
    assert_eq!(errors, [5, 12]);
}

#[test]
fn bad_iteration_does_not_disable_future_seeds() {
    let m = map();
    let bad = Seed::Iteration.resolve(0, 0, 0);
    let lua = format!(
        "return function(x,y,z,u,t,s) if s=={bad} then error('bad seed') end return 55,0,0,0 end"
    );
    let s = snapshot(
        json!({"scenes":[{"file":"a.lua","seconds":1,"seed":"iteration"}, {"file":"b.lua","seconds":1}]}),
        &[
            ("a.lua", lua.as_bytes()),
            ("b.lua", b"return function() return 20,0,0,0 end"),
        ],
    );
    let mut live = s.cursor(&m, 4).unwrap().streaming();
    let mut frame = [0; 12];
    let mut errors = vec![];
    for slot in 0..12 {
        live.render_into(slot, &mut frame, |sample, _| {
            errors.push(sample);
            Ok(())
        })
        .unwrap();
        assert_eq!(frame[1], if slot < 8 { 20 } else { 55 });
    }
    assert_eq!(errors, [0]);
}

#[test]
fn live_recovery_stops_when_all_scenes_fail() {
    let m = map();
    let s = snapshot(
        json!({"scenes":[{"file":"bad.lua","seconds":1},{"file":"bad.lua","seconds":1}]}),
        &[("bad.lua", b"return function() return nil end")],
    );
    let mut live = s.cursor(&m, 4).unwrap().streaming();
    let mut errors = vec![];
    for slot in [0, 1] {
        let result = live.render_into(slot, &mut [0; 12], |sample, _| {
            errors.push(sample);
            Ok(())
        });
        assert_eq!(result.unwrap_err().to_string(), "no playable scenes remain");
    }
    assert_eq!(errors, [0, 4]);
}
