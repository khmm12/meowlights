//! Bounded YAML reads and surgical writes against the same document model.
use anyhow::{Context, Result, ensure};
use oneyaml::{Document, Limits, NodeRef, NodeStyle, Path, Settings, Value};
use serde::de::DeserializeOwned;

const MAX_BYTES: usize = 256 * 1024;
const SETTINGS: Settings = Settings::new().limits(
    Limits::untrusted()
        .max_document_size(MAX_BYTES)
        .max_scalar_len(64 * 1024)
        .max_documents(1)
        .max_depth(16)
        .max_typed_depth(32)
        .alias_budget(0),
);

fn document(bytes: &[u8]) -> Result<Document> {
    ensure!(bytes.len() <= MAX_BYTES, "YAML exceeds {MAX_BYTES} bytes");
    let source = std::str::from_utf8(bytes).context("YAML must be UTF-8")?;
    // Strict oneyaml settings already reject duplicate keys and extra documents.
    let doc = Document::parse_with(source, &SETTINGS)?;
    validate(doc.root().context("expected a YAML document")?)?;
    Ok(doc)
}

fn validate(node: NodeRef<'_>) -> Result<()> {
    let offset = node.span().start;
    ensure!(
        node.alias_name().is_none(),
        "YAML aliases are not allowed (byte {offset})"
    );
    ensure!(
        node.anchor().is_none(),
        "YAML anchors are not allowed (byte {offset})"
    );
    ensure!(
        node.tag()?.is_none(),
        "YAML tags are not allowed (byte {offset})"
    );
    if let Some(map) = node.as_mapping() {
        for (key, value) in map.iter() {
            validate(key)?;
            let offset = key.span().start;
            let key = key
                .as_str()
                .with_context(|| format!("YAML keys must be strings (byte {offset})"))?;
            ensure!(
                key != "<<",
                "YAML merge keys are not allowed (byte {offset})"
            );
            validate(value)?;
        }
    } else if let Some(seq) = node.as_sequence() {
        for item in seq.iter() {
            validate(item)?;
        }
    }
    Ok(())
}

pub(super) fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    // Deserialize resolved values so a plain number or bool is not silently read as text.
    Ok(oneyaml::from_value_with(
        document(bytes)?.to_value()?,
        &SETTINGS,
    )?)
}

pub(super) fn assign(bytes: &[u8], id: &str, playlist: &str) -> Result<Vec<u8>> {
    let path = Path::new().with_key("devices").with_key(id);
    set_entry(bytes, &path, "playlist", Value::from(playlist))
}

pub(super) fn transition(
    bytes: &[u8],
    scene_index: usize,
    value: &serde_json::Value,
) -> Result<Vec<u8>> {
    ensure!(value.is_object(), "transition must be an object");
    let path = Path::new().with_key("scenes").with_index(scene_index);
    set_entry(bytes, &path, "transition", oneyaml::to_value(value)?)
}

fn set_entry(bytes: &[u8], parent: &Path, key: &str, value: Value) -> Result<Vec<u8>> {
    let mut doc = document(bytes)?;
    let mut expected = doc.to_value()?;
    let mut object = &mut expected;
    for segment in parent.segments() {
        object = match segment {
            oneyaml::PathSegment::Key(key) => object.get_mut(key.as_str()),
            oneyaml::PathSegment::Index(index) => object.get_mut(*index),
            _ => None,
        }
        .with_context(|| format!("missing {parent}"))?;
    }
    object
        .as_mapping_mut()
        .with_context(|| format!("{parent} must be a mapping"))?
        .insert(Value::from(key), value.clone());

    // A flow mapping in a block parent would otherwise be reformatted as a block.
    let was_flow_mapping = doc
        .get_path(parent)
        .and_then(|node| node.get(key))
        .is_some_and(|node| node.text().starts_with('{'));
    let mut node = doc.get_path_mut(parent)?;
    if was_flow_mapping {
        node.insert_styled(key, value, NodeStyle::Flow)?;
    } else {
        node.insert(key, value)?;
    }
    let edited = doc.to_string().into_bytes();
    ensure!(
        document(&edited)?.to_value()? == expected,
        "edit at {parent}.{key} changed unexpected values"
    );
    Ok(edited)
}

#[cfg(test)]
mod tests;
