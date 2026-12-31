[← MeowLights](../README.md) · [Русский](playback.ru.md)

Run examples from the source root. In the native kit, replace `./target/release/meowlights` with `./meowlights`.

# One timeline, three outputs

[The demo](../examples/show.json) combines Lua fireflies, a WASM solstice and a falling wave. After building the CLI and installing the WASM target, build these modules once. Skip both loops if they are already built. The commands below never contact a device.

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

- Streaming `server run` also accepts `"seed":"session"` and `"seed":"iteration"` for effects. See [seed modes](config.md#vary-an-effect). Offline renders and standalone `serve` use the deterministic first lap.
- Paths resolve relative to the JSON file. Only load trusted local scores. Each `seconds` includes the incoming `fade_ms`; omitted seed and fade default to zero. A single scene loops without a transition. Both animations advance during every blend, including last → first.
- [Lua and WASM shaders](config.md) can return their own RGBW. Scene `fade_ms` overrides the global duration, including `0` for a cut.
- Without `transition`, the fade covers the entire installation at once. A [mask](../transitions/helix.rs) returns the arrival time per point in [0,1] via `meowlights::transition!`. `feather` is the fraction of the fade spent blending each light (strictly between 0 and 1). Masks require two or more scenes and a positive fade.
- Standalone `serve` precomputes the cycle. A worker checks the score and asset contents every 400 ms. It renders a replacement, rechecks its inputs, then crossfades to its start over half a second. A rejected edit leaves playback running. For multi-file updates, stage versioned assets and atomically replace the score last. Restart for a new map, device or frame rate.
- Limits for `show` and `serve`: 128 scenes, 1 hour, 8 MiB per asset (including recordings), 32 MiB of assets in total, 64 MiB per rendered cycle. Allow memory for two cycles plus compilation when reloading `serve`. `--json serve` reports the initial hashes, processed frames, missed slots, maximum send gap and reload count on exit.

`show`, `config render`, and offline previews and exports still render the requested frames and report their hashes. `server run` instead uses [streaming playback](server.md#streaming-playback) and does not report a full-cycle frame hash.

### Reuse a recorded scene

**Breaking change in 0.10:** `layout` now hashes a binary record, not JSON. Recompute it only with the verified original map, update recorded scenes and reapprove the result after comparing `wire_sha256`. Old fingerprints are rejected. The input to SHA-256 is ASCII `meowlights/layout`, bytes `00 01`, one byte (2 or 3 for surface dimension), site and LED counts (u32), normalized (X, Y, Z, U) coordinates (f32, zero is +0) in logical order, then one zero-based site index (u32) per physical address. All multibyte values are little-endian. Use the exact U seen by masks; do not reconstruct it from rounded XYZ.

A trusted local score can mix `.wrgb` clips with procedural scenes. Use `./meowlights --json inspect --map tree.json` on the **original** capture. Paste the `layout` fingerprint (not `map_sha256`) in place of `LAYOUT` below. Set `fps` to the clip's recording rate, not the output rate.

```json
{"scenes":[{"file":"frames/movie.wrgb","seconds":30,"fps":25,"layout":"LAYOUT"}]}
```

Review with `./meowlights --json show show.json --map tree.json --fps 30`. The clip loops inside its dwell; the renderer interpolates between source frames, including across wrap. If you have a reference, compare the offline `wire_sha256` at the same output rate. A headerless recording cannot identify its own map: never relabel it to pass a check. Re-render after remapping. Recordings stay local, outside portable projects and the shared library. For a fixed server snapshot see [local shows](server.md).

### Optional Twinkly transport (experimental)

**`serve --device` streams to hardware.** This takes over one Gen II RGBW controller, not an entire group. Stop other streamers first: even a login can disturb another session. Use a trusted LAN; the controller protocol uses plaintext HTTP and UDP. Supply a private JSON file outside Git with `ip` (private IPv4), `uid` (device UUID), `code` (product code), `fw` (firmware string), `count` (LED count) and `playlist` (onboard playlist UUID). No credentials in the file. Preview offline first.

```sh
./target/release/meowlights serve examples/show.json --map tree.json --device device.json --duration 18
```

Requires the pinned playlist mode, matching profile, firmware and two matching ordered layout reads. After the first acknowledged HTTP frame, UDP v3 carries the stream.

When the player takes over RT (not [follow_rt](server.md#follow_rt)), the monitor waits 150 ms between mode checks. Each mode GET has a 1.1 s timeout. On a connection failure, timeout or HTTP 408, 502, 503 or 504, the monitor retries once after 100 ms while streaming continues. A second failure ends playback. A confirmed manual mode change stops the stream immediately without restoring the playlist. Writes are never retried. On Ctrl+C or normal stop, the player attempts to restore the previous playlist entry if still in RT. It cannot restore exact track time, detect another RT sender, guarantee UDP delivery or recover from a crash or network loss. An unacknowledged mode change requires manual verification. Tested on a loopback emulator; not yet verified on physical controllers. Streaming does not save movies.

## Bring your own map

```sh
./target/release/meowlights --json inspect --map tree.json
./target/release/meowlights --json preview effects/fireflies.lua --map tree.json -o tree.mp4
./target/release/meowlights --json export effects/fireflies.lua --map tree.json --max-frames 300 -o tree-frames
```

For camera maps, `source` is `2d` or `3d`, `synthesized` is `false`, and `coordinates` is a wire-ordered array of objects with `x`, `y` and, for volumes, `z`. See the [synthetic example](../examples/spruce.json). Axes normalize separately. Coincident points share a sample but retain their physical addresses. Factory `linear` maps (`synthesized: true`, strictly increasing `x`) render in wire order along a horizontal strip, not as measured positions. Omit `--map` to simulate the spruce.

- `movie.wrgb` — headerless frames, four bytes **W R G B** per physical LED. Re-render after remapping. Share the script or WASM, not the recording.
- `movie.xled` — text interchange (`frames leds 4 fps`, then one hex row per frame), not an official Twinkly app import.
- `manifest.json` — map, effect and frame hashes plus timing and loop checks. Compare `wire_sha256` between preview and export before using the recording. `--max-frames` is a user-supplied budget after storage overhead, not a device query.

`--json` returns one object on stdout. Errors return a nonzero exit code and `ok: false`; help and version are plain text. Review `check_loop: true` before sharing: the effect may be static, the end may not match the start, or the boundary change may be unusually large. This is a heuristic, not visual certification.

## Onboard movies without a server (experimental)

The controller plays **recorded frames**, not Lua or WASM. Use an `export` folder, or `show --export` to bake a whole show including its spatial transitions into one movie. Use the exact same saved map file for export and planning. [Example collection](../examples/library.json):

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

**Online plan.** The controller must report RGBW (4 bytes per LED), movie capacity, a consistent inventory and the pinned onboard playlist, in `playlist` or `effect` mode. MeowLights checks the device ID, model, firmware and layout against your private profile and map, not a list of supported models. Tested against an emulator, not physical hardware. Stop other writers and streamers, including the phone app: login can interrupt their sessions. The controller lock covers only cooperating processes under the same user on this host.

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