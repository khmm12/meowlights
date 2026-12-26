---
name: effect-designer
description: Use for spatial MeowLights Lua and WASM shader design.
---
# Design for the surface

Inspect the map first. Keep a single readable gesture and enough base light to retain the silhouette. Use a foreground with a distinct direction and a secondary motion at a different speed. Avoid full-field blinking.

**Tree:** y runs base to crown, x and z span −1 to 1. Wrap `u` (turns) through sine/cosine; do not make a line jump at u=0. A crest `exp(4*(cos(2*pi*(y-phase)+0.6*sin(2*pi*u))-1))` climbs once per cycle. Keep the crest wider than several gaps between LEDs.

**Curtain:** z=0; u spans left to right. Design for the number of columns, not the address count. A slanted front or falling ribbons survive sparse sampling better than fine text. Keep dark gaps between motifs.

Start with `save_effect` and a `.lua` asset using this complete 8-second loop:

```lua
local tau = 2*math.pi
return function(x,y,z,u,t,seed)
  local phase = (t%8)/8
  local band = math.exp(4*(math.cos(tau*(y-phase)+0.6*math.sin(tau*u))-1))
  local spark = (0.5+0.5*math.sin(43*x+97*y+15*z+seed+tau*phase*3))^16
  return 36+200*band, 9+95*band, 19, 3+spark*(24+160*band)
end
```

Only math without random is available. Return four finite RGBW codes (0..255). Avoid state, counters and per-site tables. For Rust use the reviewed local SDK build from `meowlights`; MCP accepts compiled standard base64 `.wasm`, never source compilation. Validate at t=0 then inspect a full loop and refine. Keep seed and sample rate fixed between iterations. No hardware I/O.
