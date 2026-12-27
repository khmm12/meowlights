use super::*;
use serde::Deserialize;
use serde_json::{Value as Json, json};

#[test]
fn rejects_unsupported_yaml_even_in_ignored_fields() {
    for (yaml, expected) in [
        ("a: 1\na: 2\n", "duplicate"),
        ("a: [{foo: 1, \"f\\u006fo\": 2}]", "duplicate"),
        ("a: &a test", "anchor"),
        ("a: [{&a foo: bar}]", "anchor"),
        ("a: *missing", "alias"),
        ("a: !!str test", "tag"),
        ("a: ! [test]", "tag"),
        ("a: {foo: 1, <<: {b: 2}}", "merge"),
        ("a: [\"<<\", {'<<': nope}]", "merge"),
        ("a: 1\n---\nb: 2\n", "document"),
        ("a: {? [x, y]: 1}", "string"),
    ] {
        let error = parse::<serde::de::IgnoredAny>(yaml.as_bytes()).unwrap_err();
        assert!(
            error.to_string().to_lowercase().contains(expected),
            "{yaml:?}: {error:#} (expected {expected})"
        );
    }
}

#[test]
fn limits_bytes_depth_and_scalars() {
    assert!(parse::<Json>(&vec![b' '; MAX_BYTES + 1]).is_err());
    let nested = format!("{}null{}", "[".repeat(32), "]".repeat(32));
    assert!(parse::<Json>(nested.as_bytes()).is_err());
    let large_scalar = format!("a: '{}'", "a".repeat(65_537));
    assert!(parse::<Json>(large_scalar.as_bytes()).is_err());
    assert!(parse::<Json>(b"a: \xff").is_err());
}

#[test]
fn typed_read_uses_resolved_yaml_not_plain_scalar_coercion() {
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Typed {
        name: String,
        fps: u32,
    }
    let parsed = parse::<Typed>(b"---\nname: '# &anchor *alias !tag <<'\nfps: 30\n...\n").unwrap();
    assert_eq!(parsed.name, "# &anchor *alias !tag <<");
    assert_eq!(parsed.fps, 30);
    for source in [
        "name: 42\nfps: 30\n",
        "name: fir\nfps: '30'\n",
        "name: fir\nfps: 30\nextra: true\n",
    ] {
        assert!(parse::<Typed>(source.as_bytes()).is_err(), "{source}");
    }
}

#[test]
fn assign_changes_only_the_existing_scalar() {
    let input = b"# header\r\nversion: 1\r\ndevices:\r\n  \"fir\":\r\n    uid: abc\r\n    'playlist': 'old'  # keep inline\r\n  other: {uid: xyz, playlist: old}\r\n# footer";
    let expected = b"# header\r\nversion: 1\r\ndevices:\r\n  \"fir\":\r\n    uid: abc\r\n    'playlist': 'new'  # keep inline\r\n  other: {uid: xyz, playlist: old}\r\n# footer";
    assert_eq!(assign(input, "fir", "new").unwrap(), expected);
    assert_eq!(assign(input, "fir", "old").unwrap(), input);
}

#[test]
fn assign_inserts_into_block_and_flow_without_touching_siblings() {
    let input = b"devices:\n  fir:\n    uid: abc # keep\n\n  # other\n  oak: {uid: def}\n";
    let expected = b"devices:\n  fir:\n    uid: abc # keep\n    playlist: winter\n\n  # other\n  oak: {uid: def}\n";
    assert_eq!(assign(input, "fir", "winter").unwrap(), expected);
    let updated = assign(input, "oak", "null").unwrap();
    assert!(updated.starts_with(
        b"devices:\n  fir:\n    uid: abc # keep\n\n  # other\n  oak: {uid: def, playlist: "
    ));
    assert_eq!(
        parse::<Json>(&updated).unwrap()["devices"]["oak"]["playlist"],
        "null"
    );
    assert!(assign(input, "nonexistent", "winter").is_err());
}

#[test]
fn replace_block_transition_removes_stale_keys_and_leaves_other_bytes() {
    let input = b"version: 1\ntransition: {type: helix, duration: 2s}\nscenes:\n  - effect: fireflies\n    duration: 5s  # keep duration\n    transition:  # keep block comment\n      type: cascade\n      duration: 1500ms\n      feather: 0.35\n\n  # keep this scene's comment\n  - {effect: tide, duration: 10s, transition: {type: crossfade}}\n# footer\n";
    let expected = b"version: 1\ntransition: {type: helix, duration: 2s}\nscenes:\n  - effect: fireflies\n    duration: 5s  # keep duration\n    transition:  # keep block comment\n      type: cut\n\n  # keep this scene's comment\n  - {effect: tide, duration: 10s, transition: {type: crossfade}}\n# footer\n";
    assert_eq!(
        transition(input, 0, &json!({"type":"cut"})).unwrap(),
        expected
    );
    assert!(transition(input, 2, &json!({"type":"cut"})).is_err());
}

#[test]
fn replace_and_insert_inline_transition_without_reformatting_scene() {
    let input = b"scenes: [{effect: a, duration: 3s, transition: {type: helix, feather: 0.4}}, {effect: b, duration: '5s'}] # keep\n";
    let expected = b"scenes: [{effect: a, duration: 3s, transition: {type: cut}}, {effect: b, duration: '5s'}] # keep\n";
    assert_eq!(
        transition(input, 0, &json!({"type":"cut"})).unwrap(),
        expected
    );
    let expected = b"scenes: [{effect: a, duration: 3s, transition: {type: helix, feather: 0.4}}, {effect: b, duration: '5s', transition: {type: cut}}] # keep\n";
    assert_eq!(
        transition(input, 1, &json!({"type":"cut"})).unwrap(),
        expected
    );
}

#[test]
fn replace_transition_preserves_bom_and_document_markers() {
    let input = b"\xef\xbb\xbf---\r\nscenes:\r\n  - effect: fireflies\r\n    duration: 5s\r\n    transition: {type: crossfade}   # keep\r\n...\r\n# footer";
    let expected = b"\xef\xbb\xbf---\r\nscenes:\r\n  - effect: fireflies\r\n    duration: 5s\r\n    transition: {type: cut}   # keep\r\n...\r\n# footer";
    assert_eq!(
        transition(input, 0, &json!({"type":"cut"})).unwrap(),
        expected
    );
}

#[test]
fn insert_block_transition_preserves_neighbor_and_crlf() {
    let input = b"# begin\r\nscenes:\r\n- effect: a\r\n  duration: 10s  # keep\r\n- effect: b\r\n  duration: 15s\r\n# end\r\n";
    let expected = b"# begin\r\nscenes:\r\n- effect: a\r\n  duration: 10s  # keep\r\n  transition:\r\n    type: cut\r\n- effect: b\r\n  duration: 15s\r\n# end\r\n";
    assert_eq!(
        transition(input, 0, &json!({"type":"cut"})).unwrap(),
        expected
    );
}
