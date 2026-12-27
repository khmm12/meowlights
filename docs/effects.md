[← MeowLights](../README.md) · [Русский](effects.ru.md)

Run examples from the source root. In the native kit, replace `./target/release/meowlights` with `./meowlights`.

# Write your first effect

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
- Write Lua and WASM effects as pure functions of position, time and seed. The server may join a loop mid-scene or skip slots, so the same inputs must give the same color without counters, mutable state or previous frames. A Lua VM can persist across frames; it exposes `math` without `random` or `randomseed`, and no `os`, `io`, `require`, `print` or loaders.

For agent-assisted authoring, give your coding agent [the skill](../skills/meowlights/SKILL.md) and a brief such as *amber lights gathering into a spiral over dark green branches*. The agent writes the shader. The CLI runs it; there is no model inside the CLI.

### Rust → WebAssembly

```sh
rustup target add wasm32-unknown-unknown
./target/release/meowlights new effect pulse
./target/release/meowlights build pulse.rs -o pulse.wasm
./target/release/meowlights preview pulse.wasm -o pulse.mp4
```

The CLI embeds the [SDK](../crates/sdk/src/lib.rs) and invokes `rustc` directly. Only compile reviewed code: the runtime does not sandbox compilation. For repeatable demos use the loop lengths below. Compile `.rs` examples first, or use prebuilt `.wasm` files from the binary kit.

| Source | Loop | Movement |
| --- | ---: | --- |
| [Fireflies](../effects/fireflies.lua) | 10 s | Amber swarm in a jade canopy |
| [Solstice](../effects/solstice.rs) | 10 s | A golden crest turns ice into raspberry |
| [Tide](../effects/tide.rs) | 8 s | A pearl crest falls through jade waves |
| [Ribbons](../effects/ribbons.rs) | 6 s | Warm threads winding through silk |
