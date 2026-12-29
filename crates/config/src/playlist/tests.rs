use super::*;
use serde_json::{Value, json};

const EFFECT: &[u8] = b"return function() return 1,2,3,4 end\n";
const MASK: &[u8] = b"return function(x,y,z,u) return y end\n";
const SHADER: &[u8] = b"return function(x,y,z,u,p,from,to) return to.r,to.g,to.b,to.w end\n";

fn fixture(key: &str) -> Option<Vec<u8>> {
    match key {
        "effects/a.lua" => Some(EFFECT.to_vec()),
        "effects/b.wasm" => Some(b"\0asm\x01\0\0\0".to_vec()),
        "transitions/rise.lua" => Some(MASK.to_vec()),
        "transitions/helix.wasm" => Some(b"\0asm\x01\0\0\0".to_vec()),
        "transitions/dawn.shader.lua" => Some(SHADER.to_vec()),
        "transitions/dusk.shader.wasm" => Some(b"\0asm\x01\0\0\0".to_vec()),
        _ => None,
    }
}

fn compiled(yaml: &str) -> Value {
    let project = compile(yaml.as_bytes(), |key| Ok(fixture(key))).unwrap();
    let Program::Portable(project) = project.program else {
        panic!("expected portable project")
    };
    serde_json::from_slice(&project.canonical().unwrap()).unwrap()
}

fn reject(yaml: &str, expected: &str) {
    let Err(err) = compile(yaml.as_bytes(), |key| Ok(fixture(key))) else {
        panic!("accepted invalid playlist: {yaml}");
    };
    assert!(format!("{err:#}").contains(expected), "{err:#}");
}

#[test]
fn incoming_fades_keep_duration_but_only_masks_inherit_feather() {
    let value = compiled(
        "version: 1\nname: Winter evening\ntransition: {type: rise, duration: 1s, feather: 0.4}\nscenes:\n\
         - {effect: a, duration: 1s, seed: 4294967295}\n\
         - {effect: b, duration: 2s, transition: {type: crossfade}}\n\
         - {effect: a, duration: 1s, transition: {type: cut}}\n\
         - {effect: b, duration: 1s, transition: {type: dawn, duration: 500ms}}\n\
         - {effect: a, duration: 1s, transition: {type: dusk}}\n\
         - {effect: b, duration: 1s, transition: {type: helix, duration: 1ms}}\n\
         - {effect: a, duration: 1s, transition: {feather: 0.6}}\n\
         - {effect: a, duration: 1s, transition: {duration: 500ms}}\n",
    );
    assert_eq!(
        value["playlist"]["scenes"],
        json!([
            {"file":"a.lua","seconds":1,"seed":u32::MAX,"fade_ms":1000,"transition":{"file":"rise.mask.lua","feather":0.4}},
            {"file":"b.wasm","seconds":2,"seed":0,"fade_ms":1000,"transition":null},
            {"file":"a.lua","seconds":1,"seed":0,"fade_ms":0,"transition":null},
            {"file":"b.wasm","seconds":1,"seed":0,"fade_ms":500,"transition":{"file":"dawn.shader.lua"}},
            {"file":"a.lua","seconds":1,"seed":0,"fade_ms":1000,"transition":{"file":"dusk.shader.wasm"}},
            {"file":"b.wasm","seconds":1,"seed":0,"fade_ms":1,"transition":{"file":"helix.mask.wasm","feather":0.4}},
            {"file":"a.lua","seconds":1,"seed":0,"fade_ms":1000,"transition":{"file":"rise.mask.lua","feather":0.6}},
            {"file":"a.lua","seconds":1,"seed":0,"fade_ms":500,"transition":{"file":"rise.mask.lua","feather":0.4}}
        ])
    );
    assert_eq!(
        value["effects"]["a.lua"],
        std::str::from_utf8(EFFECT).unwrap()
    );
    assert_eq!(value["effects"]["b.wasm"], "AGFzbQEAAAA=");
    assert_eq!(
        value["effects"]["rise.mask.lua"],
        std::str::from_utf8(MASK).unwrap()
    );
    assert_eq!(value["effects"].as_object().unwrap().len(), 6);
}

#[test]
fn single_scene_has_no_transition_or_portable_transition_asset() {
    let value = compiled(
        "version: 1\ntransition: {type: rise, duration: 1s}\nscenes: [{effect: a, duration: 1s}]\n",
    );
    let scene = &value["playlist"]["scenes"][0];
    assert_eq!(scene["fade_ms"], 0);
    assert_eq!(scene["transition"], Value::Null);
    assert_eq!(value["effects"].as_object().unwrap().len(), 1);
}

#[test]
fn no_defaults_means_cut_and_masks_default_to_quarter_width() {
    let value = compiled(
        "version: 1\nscenes:\n\
         - {effect: a, duration: 1s, transition: {type: rise, duration: 200ms}}\n\
         - {effect: b, duration: 1s}\n",
    );
    assert_eq!(
        value["playlist"]["scenes"][0]["transition"]["feather"],
        0.25
    );
    assert_eq!(value["playlist"]["scenes"][1]["fade_ms"], 0);
}

#[test]
fn shader_and_wrap_render_with_incoming_scene_durations() {
    let project = compile(
        b"version: 1\ntransition: {type: crossfade, duration: 500ms}\nscenes:\n\
        - {effect: a, duration: 1s}\n\
        - {effect: b, duration: 1s, transition: {type: dawn, duration: 750ms}}\n",
        |key| {
            Ok(match key {
                "effects/a.lua" => Some(b"return function() return 20,0,0,0 end".to_vec()),
                "effects/b.lua" => Some(b"return function() return 200,0,0,0 end".to_vec()),
                "transitions/dawn.shader.lua" => {
                    Some(b"return function() return 97,0,0,0 end".to_vec())
                }
                _ => None,
            })
        },
    )
    .unwrap();
    let target = meowlights_studio::Target::from_capture(
        br#"{"source":"2d","synthesized":false,"coordinates":[{"x":0,"y":0},{"x":1,"y":1}]}"#,
        true,
    )
    .unwrap();
    let rendered = project.render(&target, 4).unwrap();
    let red = rendered
        .data
        .as_chunks::<8>()
        .0
        .iter()
        .map(|f| f[1])
        .collect::<Vec<_>>();
    assert_eq!(red, [200, 110, 20, 20, 20, 97, 97, 200]);
}

#[test]
fn resolve_only_safe_exact_keys_and_reject_ambiguity() {
    let yaml = b"version: 1\nscenes: [{effect: a, duration: 1s}, {effect: a, duration: 1s}]\n";
    let mut keys = Vec::new();
    compile(yaml, |key| {
        keys.push(key.to_owned());
        Ok(fixture(key))
    })
    .unwrap();
    assert_eq!(keys, ["effects/a.lua", "effects/a.wasm"]);

    let error = compile(yaml, |_| Ok(Some(EFFECT.to_vec()))).err().unwrap();
    assert!(format!("{error:#}").contains("scenes[0].effect: ambiguous"));

    let yaml = b"version: 1\ntransition: {type: rise, duration: 100ms}\nscenes: [{effect: a, duration: 1s}, {effect: a, duration: 1s}]\n";
    let error = compile(yaml, |key| {
        Ok(if key == "transitions/rise.shader.wasm" {
            Some(Vec::new())
        } else {
            fixture(key)
        })
    })
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("transition.type: ambiguous"));

    for id in ["../a", "a.lua", "a.mask", "a.shader", "A", "a\\\\b", "a/b"] {
        let yaml = format!("version: 1\nscenes: [{{effect: '{id}', duration: 1s}}]\n");
        let error = compile(yaml.as_bytes(), |_| panic!("invalid ID reached loader"))
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("scenes[0].effect"));
    }
}

#[test]
fn dynamic_seeds_round_trip_only_on_effects() {
    for seed in ["session", "iteration"] {
        let yaml = format!("version: 1\nscenes: [{{effect: a, duration: 1s, seed: {seed}}}]");
        assert_eq!(compiled(&yaml)["playlist"]["scenes"][0]["seed"], seed);
        reject(&yaml.replace("effect: a", "recording: a, fps: 30"), "seed");
    }
    for seed in ["'7'", "null", "true", "1.5", "random", "{session: null}"] {
        reject(
            &format!("version: 1\nscenes: [{{effect: a, duration: 1s, seed: {seed}}}]"),
            "seed",
        );
    }
}

#[test]
fn strict_schema_and_transition_validation() {
    for (yaml, expected) in [
        ("version: 2\nscenes: []", "version"),
        ("version: 1\nscenes: []", "scenes"),
        ("version: 1\nextra: 1\nscenes: []", "extra"),
        (
            "version: 1\nscenes: [{effect: a, duration: 1s, unknown: true}]",
            "unknown",
        ),
        (
            "version: 1\nscenes: [{effect: a, duration: 1s, seed: -1}]",
            "seed",
        ),
        (
            "version: 1\nscenes: [{effect: a, duration: 1s, seed: 4294967296}]",
            "seed",
        ),
        (
            "version: 1\nscenes: [{effect: a, duration: 1s, transition: null}]",
            "transition",
        ),
        ("version: 1\nscenes: [{effect: a, duration: 1}]", "duration"),
        (
            "version: 1\nscenes: [{effect: a, duration: 1000ms}]",
            "scenes[0].duration",
        ),
        (
            "version: 1\nscenes: [{effect: a, duration: 0s}]",
            "scenes[0].duration",
        ),
        (
            "version: 1\nscenes: [{effect: a, duration: 3600s}, {effect: a, duration: 1s}]",
            "1 hour",
        ),
        (
            "version: 1\nscenes: [{effect: missing, duration: 1s}]",
            "scenes[0].effect: missing",
        ),
    ] {
        reject(yaml, expected);
    }

    for (transition, field) in [
        ("type: typo, duration: 1s", "type"),
        ("type: '../rise', duration: 1s", "type"),
        ("type: crossfade", "duration"),
        ("type: crossfade, duration: 0ms", "duration"),
        ("type: crossfade, duration: 1001ms", "duration"),
        ("type: crossfade, duration: 4294967295s", "duration"),
        ("type: cut, feather: 0.3", "feather"),
        ("type: crossfade, duration: 1s, feather: 0.3", "feather"),
        ("type: dawn, duration: 1s, feather: 0.3", "feather"),
        ("type: rise, duration: 1s, feather: .nan", "feather"),
        ("type: rise, duration: 1s, feather: 1", "feather"),
    ] {
        let yaml = format!(
            "version: 1\nscenes:\n- {{effect: a, duration: 1s}}\n- {{effect: b, duration: 1s, transition: {{{transition}}}}}\n"
        );
        reject(&yaml, &format!("scenes[1].transition.{field}"));
    }
}

#[test]
fn total_project_budget_counts_base64_and_json_escaping() {
    let check = |count, load: &mut dyn FnMut(&str) -> Option<Vec<u8>>| {
        let mut yaml = "version: 1\nscenes:\n".to_owned();
        for id in 0..count {
            yaml.push_str(&format!("- {{effect: asset{id}, duration: 1s}}\n"));
        }
        let error = compile(yaml.as_bytes(), |key| Ok(load(key))).err().unwrap();
        assert!(
            format!("{error:#}").contains("project exceeds 8 MiB"),
            "{error:#}"
        );
    };
    check(2, &mut |key| {
        key.ends_with(".wasm").then(|| {
            let mut bytes = vec![0; 4 << 20];
            bytes[..4].copy_from_slice(b"\0asm");
            bytes
        })
    });
    check(6, &mut |key| {
        key.ends_with(".lua").then(|| vec![1; 256 << 10])
    });
}
