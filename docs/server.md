[← MeowLights](../README.md) · [Русский](server.ru.md)

# Connected Mode: a private library and player

Keep MCP on the **tool runner**, not on the public internet. The same stdio process can use a paired HTTPS profile over a LAN or VPN. The model provider needs no route to your home. If the runner cannot reach the server, send a `.meow.json` file instead. No relay or inbound connection to the runner.

**Try it on one machine.** Run these commands in the unpacked kit (in a source checkout substitute `./target/release/meowlights`). Use a private directory. The default `127.0.0.1:7491` is local only. For two machines, pass `--listen PRIVATE_IPV4:7491` at initialization. Use a fixed LAN or VPN address; restrict the port to trusted peers with a firewall. Do not forward the port or put it behind public ingress.

```sh
./meowlights server init --state .meowlights-server
./meowlights server invite --state .meowlights-server --role author -o editor.meow-invite
./meowlights server run --state .meowlights-server --allow examples/winter.meow.json
```

**On the runner**, use another terminal. Transfer the invitation securely; it carries a one-use secret and the server certificate. Pair within ten minutes. Keep the grant ID printed by `invite`. Use the JSON below in place of the [local MCP entry](agents.md), substituting absolute paths. Give each agent its own profile and workspace.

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
- `operator` also gets `play_project` and `stop_player`. The server pre-renders trusted portable projects (`--allow FILE`) and local scores (`--allow-show FILE`) at startup (repeatable, up to 32 cycles / 128 MiB). Approval exposes metadata, not source. To approve a draft, pull it with `remote --profile PROFILE pull REV -o NEW_FILE`, review it offline and restart with the reviewed file. Automatic playback is off by default.

**Playback:** check `status` for `live`, `approved`, `instance` and the target. Run `remote --profile PROFILE play REV --instance INSTANCE` only on an idle player. `starting` is not success: check for `playing` and increasing `frames`. Disconnecting does not stop the loop. Use `remote --profile PROFILE stop SESSION` and verify `idle`. A new boot invalidates old instance IDs. In single-player mode `server run` is simulated unless the owner supplies **both** `--map MAP --device PIN` alongside approval. One player controls one device; see the [transport limitations](playback.md). Ctrl+C attempts restoration; check the controller on failure.

**Privacy:** keep server state, invitations and profiles out of Git, chat and shared folders. Protect them with OS permissions (private ACLs on Windows). The profile is a bearer credential until revoked. On the server, `server revoke --state .meowlights-server GRANT_ID` invalidates the invite/profile and signals any session started by it to stop. It does not erase downloaded copies. If pairing fails after redemption, revoke and issue a new invitation.

## Local shows and automatic playback

`--allow-show show.json` reads a trusted [file score](playback.md) and its local assets **once**, not on each loop. In `status`, find `source: "local_show"`; its `revision` is the offline `score_sha256`. Compare `wire_sha256` and fps with `show` on the same map. Edits take effect only after a restart. No client can supply a server path. A local score is not a downloadable project.

**The following command can drive real lights.** Stop every other player first. Use a private device pin and the original map. The server process needs a writable `$HOME` for its controller lock (e.g. `-e HOME=/data` in the container). Mount the trusted files read-only, separate from writable server state.

```sh
./meowlights server run --state .meowlights-server --map tree.json --device device.json \
  --allow-show show.json --fps 30 --follow-playlist
```

Use exactly one `--allow-show` and no `--allow` with this flag. Your existing automation still controls power and selects the onboard playlist. MeowLights waits until it observes `off` and then a stable `playlist` for three seconds within the first 15 seconds after power-on. Starting the server with the lights already on does not take control. `following` describes the policy, not playback: check `state` and increasing `frames`. Manual mode changes win. Operators cannot start another show while following; stopping the active session does not disable the policy. A new off/on cycle can start the next session. A crash or loss of connectivity may prevent restoration.

Home Assistant can invalidate the session as it turns the lights on. After a single `401` immediately following `off`, the server rechecks the controller identity and signs in again. It must see `playlist` within two seconds of the last `off`, then observe the full three seconds of stability. A second failure, loss of contact or session expiry during stabilization or preflight requires a fresh off/on cycle.

If the original playlist selection cannot be restored, `state: failed` and `meowlights_failed 1` remain visible while waiting, even if the mode reads `playlist`. Check the selection manually. The server does not retry the write and exits with an error on shutdown unless a new session takes over or confirms restoration.

## Multiple devices, one library

Stop the single player first. Reuse the state and profile above. [Relay](../examples/rig.json) runs without hardware: a gold ribbon crosses a synthetic curtain and spirals up the virtual fir. Both tracks are 12 seconds. To preview, use `show examples/relay-curtain.json --map examples/relay-grid.json --preview curtain.mp4` and `show examples/relay-fir.json --preview fir.mp4`.

```sh
./meowlights server run --state .meowlights-server --rig examples/rig.json --fps 30
```

The first two commands below work with any role. The last two require an **operator** profile. Substitute `approved[].revision`, `instance` and then the running `session` from the chosen output. To try the handoff, start `curtain` with its own values, then start `fir` while the curtain plays. Stop each separately.

```sh
./meowlights remote --profile home.meow-profile status
./meowlights remote --profile home.meow-profile --target fir status
./meowlights remote --profile home.meow-profile --target fir play REV --instance INSTANCE
./meowlights remote --profile home.meow-profile --target fir stop SESSION
```

- `--rig` replaces the single-output flags. Trust this local JSON like a startup script, not a shared project. Relative paths resolve from its directory. Set `version: 1` and 1–32 `targets` with distinct `id` values matching `[a-z][a-z0-9_-]{0,31}`. Each has optional `map` (default: virtual fir), `allow` (project paths) and `allow_show` (score paths). The approval budget and `--fps` are server-wide.
- Omit `sync` for independent playback. Use the same `sync` name (same syntax as IDs) on two or more outputs with exactly one approved cycle each and the same duration. The first active track starts a shared clock; late arrivals join in phase. The last exit resets it. This aligns frame selection, not network delivery. Starting one track **never** starts its peers.
- **Real lights:** a `device` pin path requires the actual saved map and approval. Never reuse a controller or its endpoints. `follow_playlist: true` enables the policy above for that output alone. Check `live`, not `target.simulated`: a supplied map does not enable hardware.
- Roles cover **all** outputs. The library is shared; approvals, sessions and instance IDs are not. In one connected MCP process call `list_targets`, then pass `target` for layout, rendering and control. `player_status` without a target lists all players. Prometheus adds a `target` label to player metrics; library size and snapshot time remain global.

## Docker · Linux x86_64

The server image includes Winter, not FFmpeg or a compiler. On Linux, run as a non-root user. Host networking lets the server bind the exact private IP in its certificate. This example binds **only 127.0.0.1:7491**. Do not forward it. For subsequent starts skip `init`. If registry access is unavailable, load the release’s `docker-linux-x86_64.tar.gz` with `docker load -i FILE` and use `image=meowlights:ci` instead.

```sh
image=ghcr.io/khmm12/meowlights:0.8.0
mkdir -m 700 lights-data
run_lights() {
  docker run --rm --network host --read-only --cap-drop ALL \
    --user "$(id -u):$(id -g)" -v "$PWD/lights-data:/data" "$image" "$@"
}
run_lights server init --state /data/state
run_lights server run --state /data/state --allow examples/winter.meow.json
```

In another terminal use `./meowlights server health --state lights-data/state` with the native kit. This checks the pinned HTTPS listener, not a controller. Use the same state path for invitations. Keep this directory private and outside the source tree.

## Prometheus

Both exports are off by default. On `server run`, `--metrics-peer IP` enables HTTPS `GET /metrics` only for that exact private source IPv4 address. This is source filtering, **not bearer authentication**. Never configure a proxy or shared NAT as the peer. Pin the certificate from `endpoint.json` (base64 DER `certificate`, convert to PEM for `tls_config.ca_file`); never disable TLS verification.

Alternatively `--metrics-dir DIR` atomically replaces `DIR/meowlights.prom` every ten seconds. Give it a dedicated writable directory for node_exporter’s textfile collector. The last sample remains after shutdown: check `time() - meowlights_snapshot_timestamp_seconds` before trusting gauges. `meowlights_following` indicates automatic playback policy, not an active stream. `meowlights_live` means a device was configured, not that it is connected. `rate(meowlights_frames_total[2m])` counts completed frame callbacks, including simulation, not UDP delivery. Compare with `meowlights_target_fps` during playback and inspect `meowlights_skipped_frames_total` and `meowlights_playback_failures_total`. Counters reset on process restart.
