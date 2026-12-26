# MeowLights

**English** · [Русский](README.ru.md) · [MIT](LICENSE) · [CI](https://github.com/khmm12/meowlights/actions/workflows/ci.yml)

Write one light effect and try it on different RGBW installations. MeowLights samples the effect in space, so a traveling wave can wrap around a tree or cross a window curtain without knowing which LED comes next on the wire.

![Amber fireflies rising through a simulated spruce](docs/fireflies.gif)

*Fireflies, a [Lua script](effects/fireflies.lua) running on the included 360-point virtual spruce. The GIF is a screen approximation, not footage of a physical tree.*

**0.2.0 works offline by default.** Preview MP4, export recordings or run a hot-reloadable playlist. Only `serve --device` opts into experimental Twinkly streaming. No cloud account, device discovery or permanent movie writes. Not affiliated with Twinkly.

## First preview

From the repository root, use current stable Rust, Cargo, a C compiler and FFmpeg with libx264. Lua 5.4 builds into the executable. No system Lua, Python or hardware is required for this example. Cargo downloads dependencies on the first build.

```sh
cargo build --release --locked
./target/release/meowlights inspect
./target/release/meowlights preview effects/fireflies.lua -o fireflies.mp4
```

In the binary kit, use `./meowlights` instead of `./target/release/meowlights` and skip the build. Use a fresh output name each time. Only MP4 output needs FFmpeg.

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

**Only `serve --device` contacts hardware.** This takes over one Gen II RGBW controller, not an entire group. Stop other streamers first: even a login can disturb another session. Use a trusted LAN; the controller protocol uses plaintext HTTP and UDP. Supply a private JSON file outside Git with `ip` (private IPv4), `uid` (device UUID), `code` (product code), `fw` (firmware string), `count` (LED count) and `playlist` (onboard playlist UUID). No credentials in the file. Preview offline first.

```sh
./target/release/meowlights serve examples/show.json --map tree.json --device device.json --duration 18
```

Requires the pinned playlist mode, matching profile, firmware and two matching ordered layout reads. After the first acknowledged HTTP frame, UDP v3 carries the stream. A separate monitor checks mode every 500 ms. A manual mode change ends playback. On Ctrl+C or normal stop, the player attempts to restore the previous playlist entry if still in RT. It cannot restore exact track time, detect another RT sender, guarantee UDP delivery or recover from a crash or network loss. An unacknowledged mode change requires manual verification. Tested on a loopback emulator; not yet verified on physical controllers. No permanent movie upload.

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

## Development and limits

`crates/core` normalizes coordinates and runs both backends. `crates/cli` projects wire bytes, encodes video and exports files. The [CI workflow](.github/workflows/ci.yml) tests Linux, macOS and Windows; Linux also runs the MP4 smoke test. Build the sample modules and transitions above first. Then run with Python 3.10+ and FFmpeg:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --release
cargo build --locked --release
python3 tests/smoke.py target/release/meowlights
python3 tests/show.py target/release/meowlights
python3 tests/player.py target/release/meowlights
```

Single-effect commands: Defaults: 10 s, 30 fps, seed 42. `--seconds` and `--fps` each accept 1–60; hardware limits vary. Maximum 4,096 addresses and 64 MiB raw output. Lua accepts text up to 256 KiB with an 8 MiB VM limit and a 2 million instruction hook for initialization and each full frame. WASM runs in wasmi without host imports, with 8 MiB linear memory and a fuel budget. These are resource limits, not security isolation. Use trusted effects. See [third-party notices](NOTICE.md).
