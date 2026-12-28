[← MeowLights](../README.md) · [Русский](agents.ru.md)

Run examples from the source root. In the native kit, replace `./target/release/meowlights` with `./meowlights`.

# Agent Kit: from a brief to a portable show

Start with [Winter](../examples/winter.meow.json). The first command renders a 12-second loop. The second imports a snapshot for editing; keep the returned `revision`. Neither requires a playback server.

```sh
./target/release/meowlights --json project examples/winter.meow.json --sheet winter.jpg --preview winter.mp4
./target/release/meowlights --json project examples/winter.meow.json --import-into .meowlights
```

**CLI only:** give your agent [the authoring skill](../skills/meowlights/SKILL.md) and a copy of the project. Edit the copy, not a stored revision. Add `--map PATH` for a saved layout, `--effect ruby.lua --seconds 6 --seed 42` to review one asset, or `--export NEW_DIR` for wire frames. Only MP4 requires FFmpeg.

**Local MCP:** register the executable in a trusted, project-scoped stdio client. Example for Claude Code (`.mcp.json`); use the same command and arguments in the `mcp_servers.meowlights` section of Codex TOML or Hermes YAML. Replace both paths with absolute paths on the tool runner. Add `--map` and its path as two extra arguments to pin a saved map. Otherwise the only target is a simulated spruce. No ports, cloud credentials, device tools or shell needed by the client.

```json
{
  "mcpServers": {
    "meowlights": {
      "command": "/absolute/path/to/meowlights",
      "args": ["mcp", "--workspace", "/absolute/path/to/.meowlights"]
    }
  }
}
```

Try: *Open revision …, give the gold wave a longer tail, and show me the loop before and after.* Provide [effect design](../skills/effect-designer/SKILL.md), [composition](../skills/show-composer/SKILL.md) and [visual review](../skills/visual-review/SKILL.md) as needed. Only give tools to trusted agents; code and tool output may reach the model provider.

1. `list_targets` / `inspect_layout` describe the pinned map. On a [multi-device server](server.md), pass the chosen `target` ID to layout, validation, effect saving, analysis, preview and playback tools. Use `list_effects` and `read_effect` with a revision to resume work.
2. `validate_effect` checks one sample. `save_effect` takes `name`, `source` and an optional parent `revision`. Omit the parent only for a new project. Use the new digest for the next edit; saving never updates a mutable “latest”.
3. `analyze_effect` measures motion, wrap and coverage. `preview_effect` returns these plus an eight-frame JPEG. `save_playlist` takes a revision and a `playlist` object. `preview_playlist` actually runs the full cycle; add `video:true` for an MP4 **on the runner**. Files are not automatically uploaded to chat.

**Project v1** is JSON: `version: 1`, `effects` (flat ASCII names → Lua text or standard base64 `.wasm`, including [masks and shaders](config.md)), optional `playlist` ([score syntax](playback.md); asset names only). No map, credentials or filesystem references. Up to 128 assets and 8 MiB including formatting. A revision hashes the CLI’s normalized JSON; the rendered bytes also depend on map and fps. Imports validate structure, not shader behavior. Use trusted projects and a private workspace. Jobs run serially; rendering has a 60-second cooperative budget. MCP movies are limited to 3,600 frames. The quota counts revision files named by their lowercase digest and preview-* directories containing sheet.jpg or preview.mp4. Only those files count toward the byte limit. Drafts and symlinks are excluded. Archive previews or start a fresh workspace at 512 MiB or 1,024 entries; nothing is auto-evicted.
