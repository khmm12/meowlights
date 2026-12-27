//! Operator-only requests to the paired server's YAML configuration API.
use super::Studio;
use meowlights_protocol::{ConfigCommand as Command, Transition};
use rmcp::{handler::server::wrapper::Parameters, model::CallToolResult, tool, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NoOptions {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Assign {
    /// Existing device ID from get_config.
    id: String,
    /// Existing playlist ID from get_config, never a path.
    playlist: String,
    /// Configuration revision from get_config.
    if_revision: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTransition {
    /// Existing playlist ID from get_config, never a path.
    playlist: String,
    /// Zero-based incoming scene index; scene 0 controls the wrap.
    scene_index: usize,
    /// Transition type: cut, crossfade, or a transition asset ID. Named `kind` in MCP and `type` in YAML.
    kind: String,
    /// Optional duration such as 2s or 250ms.
    duration: Option<String>,
    /// Optional spatial mask feather. Omit for a shader, cut or crossfade.
    feather: Option<f64>,
    /// Configuration revision from get_config.
    if_revision: String,
}

impl Studio {
    async fn config_command(&self, command: Command) -> CallToolResult {
        self.online(move |client, _| client.config(command)).await
    }
}

#[tool_router(router = config_router, vis = "pub(super)")]
impl Studio {
    #[tool(
        description = "Read the paired server's YAML device assignments, playlists and configuration revision.",
        annotations(read_only_hint = true)
    )]
    async fn get_config(&self, Parameters(_): Parameters<NoOptions>) -> CallToolResult {
        self.config_command(Command::Get {}).await
    }

    #[tool(
        name = "assign_playlist",
        description = "On explicit request, change an existing device's YAML playlist assignment. Requires the current revision from get_config. Does not start playback or change automatic following."
    )]
    async fn assign_config_playlist(&self, Parameters(p): Parameters<Assign>) -> CallToolResult {
        self.config_command(Command::Assign {
            id: p.id,
            playlist: p.playlist,
            if_revision: p.if_revision,
        })
        .await
    }

    #[tool(
        description = "On explicit request, replace one incoming scene transition in YAML. Supply `kind` for the YAML `type` and the current revision from get_config. Does not start playback."
    )]
    async fn set_scene_transition(
        &self,
        Parameters(p): Parameters<SetTransition>,
    ) -> CallToolResult {
        self.config_command(Command::SetSceneTransition {
            playlist: p.playlist,
            scene_index: p.scene_index,
            transition: Transition {
                kind: p.kind,
                duration: p.duration,
                feather: p.feather,
            },
            if_revision: p.if_revision,
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json};

    #[test]
    fn edits_use_flat_strict_arguments() {
        assert!(
            from_value::<Assign>(json!({"id":"fir", "playlist":"winter", "if_revision":"r"}))
                .is_ok()
        );
        assert!(from_value::<Assign>(json!({"id":"fir", "playlist":"winter"})).is_err());
        assert!(
            from_value::<Assign>(
                json!({"id":"fir", "playlist":"winter", "if_revision":"r", "follow_playlist":true})
            )
            .is_err()
        );
        assert!(from_value::<NoOptions>(json!({"path":"server.yaml"})).is_err());

        let mut input =
            json!({"playlist":"winter", "scene_index":1, "kind":"cascade", "if_revision":"r"});
        let parsed: SetTransition = from_value(input.clone()).unwrap();
        assert_eq!(parsed.kind, "cascade");
        assert!(parsed.duration.is_none() && parsed.feather.is_none());
        input["type"] = json!("cascade");
        assert!(from_value::<SetTransition>(input).is_err());
        let schema = serde_json::to_value(schemars::schema_for!(SetTransition)).unwrap();
        let fields = schema["properties"].as_object().unwrap();
        assert!(fields.contains_key("kind") && fields.contains_key("scene_index"));
        assert!(!fields.contains_key("type") && !fields.contains_key("transition"));
    }
}
