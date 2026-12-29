[← MeowLights](../README.md) · [Русский](config.ru.md)

# A file-based installation (0.10)

## Try it without hardware, an agent or a server

Run in the unpacked kit. FFmpeg is only needed for video. Use `--map FILE` for saved geometry; by default you will see a simulated spruce.

```sh
./meowlights --json config check --config meowlights.yaml
./meowlights config render --config meowlights.yaml --playlist winter --preview gold.mp4
```

Both commands render whole loops offline and keep the 64 MiB per-cycle limit. A longer playlist may stream on the server even when it cannot be rendered offline in one pass; review it in shorter sections.

Use `config get --config meowlights.yaml` to read the revision even for long playlists. Like remote `get`, it checks structure and references without rendering frames. Run `config check` to validate execution and recorded frame data. Local edits still require a full rehearsal before saving.

Open [meowlights.yaml](../meowlights.yaml) and [playlists/winter.yaml](../playlists/winter.yaml). The first file sets the bind address, metrics, edit policy and which playlist belongs to each device. The second defines an ordered loop. Copy the tree to your own directory before customizing. Paths are relative to the main file. The kit's example uses Lua only. Use strict YAML 1.2 with unique keys, no custom tags, anchors, aliases or merges. Use ordinary files, not links. Mount the directory, not an individual file, for atomic replacement.

## Vary an effect

For example: `- {effect: snow, duration: 12s, seed: iteration}`. On the streaming server, `iteration` varies the seed per scene on each lap of the playlist, `session` only on a new playback session. Synchronized outputs share a random root: use matching scene indices for matching seeds. A number fixes the seed (default 0). Offline previews use a repeatable first lap, not a prediction of the next live run. An effect must actually use its seed to vary.

## Use a recorded clip

For [WRGB recordings](playback.md), run `./meowlights --json inspect --map tree.json` on the **original** capture. Substitute `layout` for `LAYOUT` below, copy the capture to `layouts/LAYOUT.json` (use that same digest in the filename) and the raw clip to `recordings/snow.wrgb`. Use one layout per playlist, the recording's own `fps` (1–240) and no seed. Omit `layout` for effect-only playlists.

```yaml
version: 1
layout: "LAYOUT"
transition: {type: crossfade, duration: 1s}
scenes:
  - {recording: snow, fps: 25, duration: 30s}
  - {effect: fireflies, duration: 10s}
```

`config check` rehearses this playlist against its saved layout. For `config render` pass `--map tree.json`. A different physical mapping fails before activation. These files are local, never part of a portable project. With automatic playback, changing recording or layout bytes requires a restart just like changing code.

## Choose a transition

The playlist's `transition` supplies defaults. An incoming scene can override `type`, `duration` or `feather`. The first transition wraps from the last scene. Each scene lasts whole seconds **including** its transition (seconds or milliseconds); the loop length does not shrink. Both effects keep moving. A single scene plays without a transition.

- `cut` is instant (the default without a transition). `crossfade` blends all LEDs at once.
- `rise` resolves to [transitions/rise.lua](../transitions/rise.lua). A static mask returns one arrival in [0,1] per unique point. `feather` is the fraction of the transition spent changing each light, strictly between 0 and 1, default 0.25. Only masks take it.
- `gilded` resolves to [transitions/gilded.shader.lua](../transitions/gilded.shader.lua). A shader receives `(x,y,z,u,p,from,to)` at each point inside the fade. `p` is linear progress, with the original colors guaranteed at the endpoints. `from` and `to` have `r`, `g`, `b`, `w` channels (0–255). Return four finite numbers in that order. The gold ribbon in the sample adds its own color, not just a mix of the two inputs. Compute the result from these inputs only; streamed playback can skip frames.
- Use `.lua` or `.wasm` for effects in `effects/` and masks in `transitions/`; put `.shader` before the extension for a shader. Exactly one match per name. For Rust use `meowlights::shader!` with `fn(Point, f32, Rgbw, Rgbw) -> Rgbw`. Build [this example](../transitions/dusk.shader.rs) from source with `./meowlights build --transition transitions/dusk.shader.rs -o transitions/dusk.shader.wasm` and the wasm32-unknown-unknown target. In [JSON scores](playback.md), override `fade_ms` per scene (zero cuts), use `"transition":{"file":"dusk.shader.wasm"}` without feather. In portable projects and MCP use flat `.mask.lua`, `.mask.wasm`, `.shader.lua` or `.shader.wasm` names, text Lua or standard base64 WASM.

## Connect an installation

Only enroll a controller with no other owner. Start with a **new** private state directory. Substitute the discovered UID for `DEVICE_UID` and in YAML before starting the server. With an existing matching state, skip initialization and enrollment. Private pins, saved geometry and credentials stay outside YAML. Do not mix `--config` with `--rig`, `--manage-devices` or static approvals. Switching modes does not migrate or overwrite old assignments. Recreate them explicitly and keep the original files for rollback.

```sh
./meowlights server init --config meowlights.yaml --state ./lights-state
./meowlights device discover
./meowlights device add DEVICE_UID --id fir --state ./lights-state
./meowlights server run --config meowlights.yaml --state ./lights-state
```

- `server.listen` is a local IPv4 address and fixed port, e.g. `0.0.0.0:7491` for all interfaces. Default: `127.0.0.1:7491`. For remote clients set a concrete `--endpoint` at initialization. HTTP sends tokens in cleartext; `--tls` enables HTTPS. See [server setup](server.md).
- `server.metrics: true` exposes unauthenticated `GET /metrics` on the same port. Off by default. Restrict access with a firewall.
- `server.prefetch: "2s"` sets how far ahead the [server renders frames](server.md#streaming-playback). Use a string with an integer and `ms` or `s`, from `50ms` to `10s` inclusive. The frame count rounds up at the server FPS, with a minimum of two. The default is `2s` in all server modes; only YAML mode can override it. No CLI flag.
- `devices.fir.uid` selects an enrollment by UID, not IP. Unmatched devices appear under `config.needs_enrollment` in status. A shared `sync` name requires at least two equal-duration tracks; it shares phase, not power.
- The watcher prepares changes before replacing idle outputs. A busy session keeps its current snapshot. `config.pending` lists delayed replacements, `targets[].approved` shows active revisions. A bad edit sets `reload_failed` and leaves the previous configuration running. Review and restart for the main API listener, metrics, FPS, prefetch, write policy, group membership, UID swaps between outputs or executable asset changes with automatic playback enabled (`restart_required`). Startup trusts the local tree; keep writers trusted. Editing a shared playlist affects all its devices.
- Optional `devices.fir.xled.listen` enables the [XLED Bridge](xled-bridge.md) for the built-in Twinkly integration in Home Assistant. Restrict the port with a firewall. Anyone who can reach this HTTP listener can control the lights. Update the host in HA after changing the port.

### Choose an automatic playback policy

With neither policy enabled, use [manual controls](server.md). `follow_playlist: true` still takes over only after `off` → stable `playlist`. Since 0.12.0, opt into [following the controller's `rt` mode](server.md#follow_rt) in `meowlights.yaml`:

```yaml
devices:
  fir:
    uid: "DEVICE_UID"
    playlist: winter
    follow_rt: true
```

`devices.<id>.follow_rt: true` requires an assigned playlist and cannot be combined with `follow_playlist: true` on the same device. Edit YAML directly; there is no CLI flag, `--rig` option or MCP switch for this policy.

## Edit the same files via CLI, HTTP(S) or MCP

`server.read_only` defaults to true. External editor changes are still watched. Set it to false locally and restart to enable write-back. `--read-only` locks the process. A server observing a switch back to read-only denies writes until restart. This controls configuration only, not library uploads, playback or private state.

Pair an [operator](server.md) and substitute the latest `revision` after **each** operation. Use `--config meowlights.yaml` instead of `--profile ...` for local edits. Local checks use the simulated map for procedural playlists and saved layouts for recordings. Remote writes validate the playback snapshots for the enrolled outputs before saving. One command edits one file; other comments and order are retained. The revision covers the entire installation including assets. On conflict read again; never blindly retry. External editors do not participate in the writer lock.

```sh
./meowlights --json config get --profile home.meow-profile
./meowlights config set-transition --profile home.meow-profile --playlist winter --scene-index 1 --type crossfade --duration 2s --if-revision REV
./meowlights config assign --profile home.meow-profile --id fir --playlist winter --if-revision NEW_REV
```

Connected operator MCP: `get_config`, `assign_playlist`, `set_scene_transition` (zero-based `scene_index`, flat `kind`, optional `duration` and `feather`, `if_revision`). HTTP(S) `POST /v1/config` accepts `{"action":"get"}`, `{"action":"assign","id":"fir","playlist":"winter","if_revision":"REV"}` or:

```json
{"action":"set_scene_transition","playlist":"winter","scene_index":1,"transition":{"type":"gilded","duration":"1500ms"},"if_revision":"REV"}
```

Only the named assignment or the full transition override can be replaced. No arbitrary paths, code uploads into this tree, server policy changes or playback commands through this endpoint. Place reviewed assets and new playlists locally first. Publishing a portable project does not install it.
