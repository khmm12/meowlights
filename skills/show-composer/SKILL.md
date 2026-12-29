---
name: show-composer
description: Use to arrange MeowLights scenes into a cyclic show.
---
# Compose for a continuous loop

Work offline from one immutable revision. `list_effects` gives the available filenames. Audition each using `preview_effect`. Alternate calm passages with brief accents. Pair motions deliberately: a rising band can hand off to a descending veil at the crown. Match the first and last scenes as carefully as adjacent ones.

Call `save_playlist` with `revision` and a `playlist` object such as:

```json
{"fade_ms":1200,"scenes":[{"file":"ruby.lua","seconds":6,"seed":42},{"file":"jade.lua","seconds":6,"seed":42}]}
```

The fade occupies the beginning of each incoming scene; do not subtract it from the cycle. Both effects move. Keep fade shorter than the shortest scene. Specify numeric seeds for repeatable output (score default 0, single effect 42). On a streaming server use `"seed":"iteration"` for a new variation each lap, `"seed":"session"` for one per playback. Offline renders use a deterministic first lap. For a spatial wipe, first save compiled mask bytes as a base64 `.mask.wasm` asset, then add `"transition":{"file":"helix.mask.wasm","feather":0.3}` on the incoming scene. The first scene controls wrap. Without a mask the fade is uniform.

Preview the **returned** revision with `preview_playlist`. Saving only checks structure. An offline full-cycle render must fit 64 MiB (`seconds × fps × LEDs × 4`), one hour and 128 scenes. MCP MP4 limit: 3600 frames. The server can stream larger projected frame volumes, but approval does not check every frame. For long work, audition short sections as separate revisions, then return to the final digest. Never silently change the requested timing. Return the project and preview, not a claim that lights are playing.
