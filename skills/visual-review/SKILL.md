---
name: visual-review
description: Use to critique MeowLights previews before delivery.
---
# Review the result, not the shader

Read `preview_effect` or `preview_playlist` image panels left to right, then top to bottom. Panels include both the first and last sampled frames. Compare the dominant shape, contrast and motion across the cut. Equal spacing can alias repeated motion; eight stills are not a smoothness test. Inspect the actual video when possible. A missing image is not a successful visual review.

- For a looping effect expect `motion`, `endpoint_matches` and no `check_loop`. Compare `seam_delta` against `median_delta` (absolute change per channel). Diagnose discontinuities before changing the palette. Playlists report wrap, not endpoint equality.
- `lit_fraction` counts LED-frame pairs with at least one channel ≥16. Near zero suggests an invisible motif. A value of one is fine with an illuminated background; inspect contrast. `peak_level` and `max_level_jump` use the frame mean of each LED’s strongest channel divided by 255, including wrap. Large jumps warrant inspection. They are not calibrated brightness or a safety certification.
- Can you describe the gesture without reading the title? If not, broaden the moving region or remove competing highlights. For a revision change one variable, then compare the same map, fps and seed. Retain the better revision.
- Verify `wire_sha256` on a matching CLI export. Deliver the MP4, distinguish saved geometry from a simulated spruce, and identify any unverified playback. Do not deploy.
