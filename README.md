# MeowLights

**English** · [Русский](README.ru.md) · [MIT](LICENSE) · [CI](https://github.com/khmm12/meowlights/actions/workflows/ci.yml)

Write one light effect and try it on different RGBW installations. MeowLights samples the effect in space, so a traveling wave can wrap around a tree or cross a window curtain without knowing which LED comes next on the wire.

![Amber fireflies rising through a simulated spruce](docs/fireflies.gif)

*Fireflies, a [Lua script](effects/fireflies.lua) running on the included 360-point virtual spruce. The GIF is a screen approximation, not footage of a physical tree.*

**0.1.1 is an offline toolkit.** It reads saved camera maps, renders MP4 and exports recordings. It does not discover devices, stream to lights or write controller memory. No account, always-on server or model subscription. Not affiliated with Twinkly.

## First preview

From the repository root, use current stable Rust, Cargo, a C compiler and FFmpeg with libx264. Lua 5.4 builds into the executable. No system Lua, Python or hardware is required for this example. Cargo downloads dependencies on the first build.

```sh
cargo build --release --locked
./target/release/meowlights inspect
./target/release/meowlights preview effects/fireflies.lua -o fireflies.mp4
```

In the binary kit, use `./meowlights` instead of `./target/release/meowlights` and skip the build. Use a fresh output name each time. Only `preview` needs FFmpeg.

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

`crates/core` normalizes coordinates and runs both backends. `crates/cli` projects wire bytes, encodes video and exports files. The [CI workflow](.github/workflows/ci.yml) tests Linux, macOS and Windows; Linux also runs the MP4 smoke test. To reproduce it with Python 3, FFmpeg and the Rust WASM target installed:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --release
cargo build --locked --release
for name in solstice tide ribbons; do
  ./target/release/meowlights build "effects/$name.rs" -o "effects/$name.wasm"
done
python3 tests/smoke.py target/release/meowlights
```

One effect per run. Defaults: 10 s, 30 fps, seed 42. `--seconds` and `--fps` each accept 1–60; hardware limits vary. Maximum 4,096 addresses and 64 MiB raw output. Lua accepts text up to 256 KiB with an 8 MiB VM limit and a 2 million instruction hook for initialization and each full frame. WASM runs in wasmi without host imports, with 8 MiB linear memory and a fuel budget. These are resource limits, not security isolation. Use trusted effects. See [third-party notices](NOTICE.md).
