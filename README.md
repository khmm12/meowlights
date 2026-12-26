# MeowLights

**English** · [Русский](README.ru.md) · [MIT](LICENSE) · [CI](https://github.com/khmm12/meowlights/actions/workflows/ci.yml)

Write one light effect and try it on different RGBW installations. MeowLights samples the effect in space, so a traveling wave can wrap around a tree or cross a window curtain without knowing which LED comes next on the wire.

![Amber fireflies rising through a simulated spruce](docs/fireflies.gif)

*Fireflies, a [Lua script](effects/fireflies.lua) running on the included 360-point virtual spruce. The GIF is a screen approximation, not footage of a physical tree.*

**0.5.0 works offline by default.** Preview MP4, export recordings or run a hot-reloadable playlist. `--device` opts into live access. Only `library apply` writes onboard movies or playlists. No cloud account or device discovery. Not affiliated with Twinkly.

## First preview

From the repository root, use current stable Rust, Cargo, a C compiler, CMake and FFmpeg with libx264. Lua 5.4 builds into the executable. No system Lua, Python or hardware is required for this example. Cargo downloads dependencies on the first build.

```sh
cargo build --release --locked
./target/release/meowlights inspect
./target/release/meowlights preview effects/fireflies.lua -o fireflies.mp4
```

In the binary kit, use `./meowlights` instead of `./target/release/meowlights` and skip the build. Use a fresh output name each time. Only MP4 output needs FFmpeg.

## Agent Kit: from a brief to a portable show

Start with [Winter](examples/winter.meow.json). The first command renders a 12-second loop. The second imports a snapshot for editing; keep the returned `revision`. Neither requires a playback server.

```sh
./target/release/meowlights --json project examples/winter.meow.json --sheet winter.jpg --preview winter.mp4
./target/release/meowlights --json project examples/winter.meow.json --import-into .meowlights
```

**CLI only:** give your agent [the authoring skill](skills/meowlights/SKILL.md) and a copy of the project. Edit the copy, not a stored revision. Add `--map PATH` for a saved layout, `--effect ruby.lua --seconds 6 --seed 42` to review one asset, or `--export NEW_DIR` for wire frames. Only MP4 requires FFmpeg.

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

Try: *Open revision …, give the gold wave a longer tail, and show me the loop before and after.* Provide [effect design](skills/effect-designer/SKILL.md), [composition](skills/show-composer/SKILL.md) and [visual review](skills/visual-review/SKILL.md) as needed. Only give tools to trusted agents; code and tool output may reach the model provider.

1. `list_targets` / `inspect_layout` describe the pinned map. Use `list_effects` and `read_effect` with a revision to resume work.
2. `validate_effect` checks one sample. `save_effect` takes `name`, `source` and an optional parent `revision`. Omit the parent only for a new project. Use the new digest for the next edit; saving never updates a mutable “latest”.
3. `analyze_effect` measures motion, wrap and coverage. `preview_effect` returns these plus an eight-frame JPEG. `save_playlist` takes a revision and a `playlist` object. `preview_playlist` actually runs the full cycle; add `video:true` for an MP4 **on the runner**. Files are not automatically uploaded to chat.

**Project v1** is JSON: `version: 1`, `effects` (flat ASCII names → Lua text or standard base64 `.wasm` / `.mask.wasm`), optional `playlist` (score syntax below; asset names only). No map, credentials or filesystem references. Up to 128 assets and 8 MiB including formatting. A revision hashes the CLI’s normalized JSON; the rendered bytes also depend on map and fps. Imports validate structure, not shader behavior. Use trusted projects and a private workspace. Jobs run serially; rendering has a 60-second cooperative budget. MCP movies are limited to 3,600 frames. Archive previews or start a fresh workspace at 512 MiB or 1,024 entries; nothing is auto-evicted.

## Connected Mode: a private library and player

Keep MCP on the **tool runner**, not on the public internet. The same stdio process can use a paired HTTPS profile over a LAN or VPN. The model provider needs no route to your home. If the runner cannot reach the server, send a `.meow.json` file instead. No relay or inbound connection to the runner.

**Try it on one machine.** Run these commands in the unpacked kit (in a source checkout substitute `./target/release/meowlights`). Use a private directory. The default `127.0.0.1:7491` is local only. For two machines, pass `--listen PRIVATE_IPV4:7491` at initialization. Use a fixed LAN or VPN address; restrict the port to trusted peers with a firewall. Do not forward the port or put it behind public ingress.

```sh
./meowlights server init --state .meowlights-server
./meowlights server invite --state .meowlights-server --role author -o editor.meow-invite
./meowlights server run --state .meowlights-server --allow examples/winter.meow.json
```

**On the runner**, use another terminal. Transfer the invitation securely; it carries a one-use secret and the server certificate. Pair within ten minutes. Keep the grant ID printed by `invite`. Use the JSON below in place of the local MCP entry, substituting absolute paths. Give each agent its own profile and workspace.

```sh
./meowlights pair editor.meow-invite --profile home.meow-profile
./meowlights remote --profile home.meow-profile status
./meowlights remote --profile home.meow-profile push examples/winter.meow.json
./meowlights remote --profile home.meow-profile list
```

```json
{"command":"/absolute/path/to/meowlights","args":["mcp","--workspace","/private/work","--profile","/private/home.meow-profile"]}
```

- `reader` (default) adds `player_status`, `list_projects` and `pull_project`. Paired clients receive the target coordinates, not the controller profile. The runner renders locally. Reconnect MCP after server changes.
- `author` adds `push_project`. A push shares **all source assets** with every reader as an immutable revision. It does not execute, approve, install or start anything. Try: *Pull the listed revision, add a warm amber finale, show the MP4, then wait for permission to push.*
- `operator` also gets `play_project` and `stop_player`. Only trusted local `--allow FILE` projects are pre-rendered at server startup (repeatable, up to 32 cycles / 128 MiB). Approval exposes metadata, not source. To approve a draft, pull it with `remote --profile PROFILE pull REV -o NEW_FILE`, review it offline and restart with the reviewed file. Nothing auto-plays.

**Playback:** check `status` for `live`, `approved`, `instance` and the target. Run `remote --profile PROFILE play REV --instance INSTANCE` only on an idle player. `starting` is not success: check for `playing` and increasing `frames`. Disconnecting does not stop the loop. Use `remote --profile PROFILE stop SESSION` and verify `idle`. A new boot invalidates old instance IDs. `server run` is simulated unless the owner supplies **both** `--map MAP --device PIN` alongside approval. One player controls one device; see the transport limitations below. Ctrl+C attempts restoration; check the controller on failure.

**Privacy:** keep server state, invitations and profiles out of Git, chat and shared folders. Protect them with OS permissions (private ACLs on Windows). The profile is a bearer credential until revoked. On the server, `server revoke --state .meowlights-server GRANT_ID` invalidates the invite/profile and signals any session started by it to stop. It does not erase downloaded copies. If pairing fails after redemption, revoke and issue a new invitation.

## Write your first effect

```sh
./target/release/meowlights new effect aurora --lang lua
./target/release/meowlights preview aurora.lua --seconds 10 -o aurora.mp4
```

Edit `aurora.lua` and render again to another path. A script returns **one function**. The host calls it for each unique position, with time in seconds. Return four finite numbers in RGBW order; channels round and saturate to 0–255.

```lua
local tau = 2 * math.pi
return function(x, y, z, u, t, seed)
    local wave = (0.5 + 0.5 * math.cos(tau * (u + y - (t % 10) / 10))) ^ 4
    return 230 * wave, 55 + 55 * wave, 178 * (1 - wave), 32 * wave
end
```

- `y` runs from base (0) to crown (1); `x` and `z` span −1 to 1. On a curtain `z = 0`.
- `u` measures one turn around the tree or runs from left to right across a sheet. Wrap angular math to avoid a visible seam.
- Use position, `t` and `seed` instead of counters. One VM persists across frames. The script environment exposes `math` without `random` or `randomseed`; no `os`, `io`, `require`, `print` or loaders.

For agent-assisted authoring, give your coding agent [the skill](skills/meowlights/SKILL.md) and a brief such as *amber lights gathering into a spiral over dark green branches*. The agent writes the shader. The CLI runs it; there is no model inside the CLI.

### Rust → WebAssembly

```sh
rustup target add wasm32-unknown-unknown
./target/release/meowlights new effect pulse
./target/release/meowlights build pulse.rs -o pulse.wasm
./target/release/meowlights preview pulse.wasm -o pulse.mp4
```

The CLI embeds the [SDK](crates/sdk/src/lib.rs) and invokes `rustc` directly. Only compile reviewed code: the runtime does not sandbox compilation. For repeatable demos use the loop lengths below. Compile `.rs` examples first, or use prebuilt `.wasm` files from the binary kit.

| Source | Loop | Movement |
| --- | ---: | --- |
| [Fireflies](effects/fireflies.lua) | 10 s | Amber swarm in a jade canopy |
| [Solstice](effects/solstice.rs) | 10 s | A golden crest turns ice into raspberry |
| [Tide](effects/tide.rs) | 8 s | A pearl crest falls through jade waves |
| [Ribbons](effects/ribbons.rs) | 6 s | Warm threads winding through silk |

## One timeline, three outputs

[The demo](examples/show.json) combines Lua fireflies, a WASM solstice and a falling wave. After building the CLI and installing the WASM target, build these modules once. Skip both loops if they are already built. The commands below never contact a device.

```sh
for name in solstice tide ribbons; do
  ./target/release/meowlights build "effects/$name.rs" -o "effects/$name.wasm"
done
for name in split helix cascade; do
  ./target/release/meowlights build --transition "transitions/$name.rs" -o "transitions/$name.wasm"
done
./target/release/meowlights show examples/show.json --preview show.mp4 --export frames
./target/release/meowlights serve examples/show.json --duration 18
```

`show` renders a complete loop. Without output options it checks the score and reports hashes. `serve` plays on a monotonic clock, skipping late slots rather than queuing frames. Without `--duration` it runs until interrupted. Both accept `--map` and `--fps`. For a **Lua-only** score no WASM toolchain is needed: save this next to the repository's `effects/` directory and run `serve` on it:

```json
{"scenes":[{"file":"effects/fireflies.lua","seconds":10,"seed":42}]}
```

- Paths resolve relative to the JSON file. Only load trusted local scores. Each `seconds` includes the incoming `fade_ms`; omitted seed and fade default to zero. A single scene loops without a transition. Both animations advance during every blend, including last → first.
- Without `transition`, the fade covers the entire installation at once. A [mask](transitions/helix.rs) returns the arrival time per point in [0,1] via `meowlights::transition!`. `feather` is the fraction of the fade spent blending each light (strictly between 0 and 1). Masks require two or more scenes and a positive fade.
- The player precomputes the cycle, so Lua GC and WASM execution stay off the frame clock. A worker checks the score and asset contents every 400 ms. It renders a replacement, rechecks its inputs, then crossfades to its start over half a second. A rejected edit leaves playback running. For multi-file updates, stage versioned assets and atomically replace the score last. Restart for a new map, device or frame rate.
- Limits: 128 scenes, 1 hour, 32 MiB of assets, 64 MiB per rendered cycle. Allow memory for two cycles plus compilation. No raw recording input or Go service supervision. `--json serve` reports the initial hashes, processed frames, missed slots, maximum send gap and reload count on exit.

### Optional Twinkly transport (experimental)

**`serve --device` streams to hardware.** This takes over one Gen II RGBW controller, not an entire group. Stop other streamers first: even a login can disturb another session. Use a trusted LAN; the controller protocol uses plaintext HTTP and UDP. Supply a private JSON file outside Git with `ip` (private IPv4), `uid` (device UUID), `code` (product code), `fw` (firmware string), `count` (LED count) and `playlist` (onboard playlist UUID). No credentials in the file. Preview offline first.

```sh
./target/release/meowlights serve examples/show.json --map tree.json --device device.json --duration 18
```

Requires the pinned playlist mode, matching profile, firmware and two matching ordered layout reads. After the first acknowledged HTTP frame, UDP v3 carries the stream. A separate monitor checks mode every 500 ms. A manual mode change ends playback. On Ctrl+C or normal stop, the player attempts to restore the previous playlist entry if still in RT. It cannot restore exact track time, detect another RT sender, guarantee UDP delivery or recover from a crash or network loss. An unacknowledged mode change requires manual verification. Tested on a loopback emulator; not yet verified on physical controllers. Streaming does not save movies.

## Bring your own map

```sh
./target/release/meowlights --json inspect --map tree.json
./target/release/meowlights --json preview effects/fireflies.lua --map tree.json -o tree.mp4
./target/release/meowlights --json export effects/fireflies.lua --map tree.json --max-frames 300 -o tree-frames
```

Use a saved Twinkly-style JSON object: `source` is `2d` or `3d`, `synthesized` is `false`, `coordinates` is a wire-ordered array of objects with `x`, `y` and, for volumes, `z`. See the [synthetic example](examples/spruce.json). Axes normalize separately. Coincident points share a sample but retain their physical addresses. Omit `--map` to simulate the spruce.

- `movie.wrgb` — headerless frames, four bytes **W R G B** per physical LED. Re-render after remapping. Share the script or WASM, not the recording.
- `movie.xled` — text interchange (`frames leds 4 fps`, then one hex row per frame), not an official Twinkly app import.
- `manifest.json` — map, effect and frame hashes plus timing and loop checks. Compare `wire_sha256` between preview and export before using the recording. `--max-frames` is a user-supplied budget after storage overhead, not a device query.

`--json` returns one object on stdout. Errors return a nonzero exit code and `ok: false`; help and version are plain text. Review `check_loop: true` before sharing: the effect may be static, the end may not match the start, or the boundary change may be unusually large. This is a heuristic, not visual certification.

## Onboard movies without a server (experimental)

The controller plays **recorded frames**, not Lua or WASM. Use an `export` folder, or `show --export` to bake a whole show including its spatial transitions into one movie. Use the exact same saved map file for export and planning. [Example collection](examples/library.json):

```json
{
  "uploads": [{"name": "Fireflies", "folder": "fireflies"}],
  "playlist": [{"upload": "Fireflies", "duration": 30}]
}
```

`folder` is relative to the collection file. Upload names are unique, printable ASCII, at most 32 bytes. Durations are whole seconds. A 10-second movie can run for 30 seconds without storing three copies. To reference an existing, verified movie use `{"existing":"MOVIE-UUID","duration":30}`. Omit `playlist` to leave the current list alone. Omit `uploads` for a playlist-only change. The supplied list is the **entire new order**, not an extension. Playlist identity, name and fades stay intact.

**Offline estimate.** If you have a saved snapshot (`fw`, `mode`, `max_movies`, `inventory` from `movies` and `playlist`), run:

```sh
./target/release/meowlights export effects/fireflies.lua --map tree.json -o fireflies
cp examples/library.json library.json
./target/release/meowlights library plan library.json --map tree.json --snapshot before.json
```

Without a snapshot, run the first two commands only. Review `budget.fits`, free slots and frames. Four extra frames per upload are an estimate, not guaranteed capacity. The planner checks the exact map and WRGB hashes, length and format. The total payload limit is 64 MiB. Never upload an old export after remapping.

**Online plan.** Only for TWS600SPP1 (600) and TWW400SPP (400), RGBW firmware 2.11.0, in `playlist` or `effect` mode with a pinned onboard playlist. Tested against an emulator, not physical hardware. Use the private profile described above. Stop other writers and streamers, including the phone app: login can interrupt their sessions. An exclusive `~/.meowlights/` lock covers only cooperating processes under the same user on this host.

```sh
./target/release/meowlights --json library plan library.json --map tree.json --device device.json
```

This logs in and reads the device, but does not write movies, playback mode or the playlist. Check the uploads and **both** playlist versions. Only a fitting plan with changes yields `approval`. Set `APPROVAL` to that value after review. The ticket is local, single-use, valid for 10 minutes and invalidated by a new online plan or stream. `apply` rereads the device; changed inputs or state require a new plan.

**Persistent write.** The example below replaces the playlist. Omit `--replace-playlist` when the list is unchanged. Use a fresh backup filename.

```sh
./target/release/meowlights library apply library.json --map tree.json --device device.json \
  --confirm "$APPROVAL" --backup original.json --replace-playlist
```

The backup contains inventory and playlist metadata, **not movie bytes**. The client never clears the library. It appends each movie once, checks metadata and capacity, then writes the playlist last. If any step fails, earlier uploads may remain. A lost acknowledgment can mean a partial or complete write: inspect the controller before retrying. Do not treat a listed UUID as proof that the frames arrived. No automatic rollback or power/mode change; select the onboard playlist separately to verify playback. Keep snapshots, approvals, exports and device files private.

## Development and limits

`crates/core` normalizes coordinates and runs both backends. `crates/studio` renders projects, metrics and previews for both `crates/cli` and `crates/mcp`. CLI also exports files. The [CI workflow](.github/workflows/ci.yml) tests Linux, macOS and Windows; Linux also runs the MP4 smoke test. Build the sample modules and transitions above first. Then run with Python 3.10+ and FFmpeg:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --release
cargo build --locked --release
python3 tests/smoke.py target/release/meowlights
python3 tests/show.py target/release/meowlights
python3 tests/player.py target/release/meowlights
python3 tests/library.py target/release/meowlights
uv run --no-project --with mcp==2.0.0 python tests/agent.py target/release/meowlights
uv run --no-project --with mcp==2.0.0 python tests/connected.py target/release/meowlights
```

Single-effect commands: Defaults: 10 s, 30 fps, seed 42. `--seconds` and `--fps` each accept 1–60; hardware limits vary. Maximum 4,096 addresses and 64 MiB raw output. Lua accepts text up to 256 KiB with an 8 MiB VM limit and a 2 million instruction hook for initialization and each full frame. WASM runs in wasmi without host imports, with 8 MiB linear memory and a fuel budget. These are resource limits, not security isolation. Use trusted effects. See [third-party notices](NOTICE.md).
