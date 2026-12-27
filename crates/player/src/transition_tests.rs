use super::*;
use serde_json::{Value, json};

fn show(a: Value, b: Value, transition: (&str, &[u8])) -> Result<Snapshot> {
    let raw = serde_json::to_vec(&json!({"fade_ms":750,"scenes":[a,b]}))?;
    Snapshot::resolve(&raw, |path, _| {
        Ok(match path.to_str().unwrap() {
            "a.lua" => b"return function(x,y,z,u,t) return 40*t,10,20,30 end".to_vec(),
            "b.lua" => b"return function(x,y,z,u,t) return 100+40*t,50,60,70 end".to_vec(),
            name if name == transition.0 => transition.1.to_vec(),
            name => panic!("unexpected asset {name}"),
        })
    })
}

fn map() -> Layout {
    Layout::parse(br#"{"source":"2d","synthesized":false,"coordinates":[{"x":1,"y":1},{"x":0,"y":0},{"x":1,"y":1}]}"#).unwrap()
}

#[test]
fn zero_overrides_global_and_other_scene_crossfades() {
    let cycle = show(
        json!({"file":"a.lua","seconds":1,"fade_ms":0}),
        json!({"file":"b.lua","seconds":1,"fade_ms":500}),
        ("", b""),
    )
    .unwrap()
    .compile(&map(), 4)
    .unwrap();
    assert_eq!(
        (0..=8).map(|k| cycle.frame(k)[1]).collect::<Vec<_>>(),
        [0, 10, 20, 30, 40, 80, 120, 130, 0]
    );
}

#[test]
fn static_lua_uses_wire_order_and_the_existing_blend() {
    let cycle = show(
        json!({"file":"a.lua","seconds":1,"fade_ms":1000,"transition":{
            "file":"transitions/rise.lua","feather":0.5}}),
        json!({"file":"b.lua","seconds":1,"fade_ms":0}),
        ("transitions/rise.lua", b"return function(x,y) return y end"),
    )
    .unwrap()
    .compile(&map(), 4)
    .unwrap();
    let frame = cycle.frame(1);
    assert_eq!([frame[1], frame[5], frame[9]], [150, 80, 150]);
}

#[test]
fn shader_uses_raw_progress_moving_inputs_and_exact_endpoints() {
    let transition = json!({"file":"motion.shader.lua"});
    let cycle = show(
        json!({"file":"a.lua","seconds":1,"fade_ms":1000,"transition":transition}),
        json!({"file":"b.lua","seconds":1,"fade_ms":500,"transition":transition}),
        (
            "motion.shader.lua",
            b"return function(x,y,z,u,p,from,to)
            if p<=0 or p>=1 then return nil end
            return from.r,to.r,80*p,from.w+to.w end",
        ),
    )
    .unwrap()
    .compile(&map(), 4)
    .unwrap();
    for (frame, expected) in [
        (0, [70, 140, 50, 60]),
        (1, [100, 150, 10, 20]),
        (4, [30, 40, 10, 20]),
        (5, [100, 50, 110, 40]),
        (6, [70, 120, 50, 60]),
    ] {
        assert_eq!(cycle.frame(frame), expected.repeat(3));
    }
    assert_eq!(cycle.frame(8), cycle.frame(0));
}

#[test]
fn shader_work_is_bounded_and_can_be_cancelled_before_sampling() {
    let snapshot = show(
        json!({"file":"a.lua","seconds":1,"fade_ms":0}),
        json!({"file":"b.lua","seconds":1,"transition":{"file":"motion.shader.lua"}}),
        (
            "motion.shader.lua",
            b"return function() while true do end end",
        ),
    )
    .unwrap();
    let layout = map();
    assert!(matches!(snapshot.compile(&layout, 4), Err(e)
        if format!("{e:#}").contains("instruction budget")));
    // Allow two dwells (open + four frames each), transition preparation,
    // and progress zero. Cancel before the first guest invocation.
    let checks = std::cell::Cell::new(0);
    assert!(matches!(snapshot.render(&layout, 4, || {
        let n = checks.get();
        checks.set(n + 1);
        n >= 12
    }), Err(e) if e.to_string() == "render cancelled"));
}
