[← MeowLights](../README.md) · [Русский](server.ru.md)

# Connected Mode: a private library and player

Keep MCP on the **tool runner**, not on the public internet. The same stdio process can use a paired HTTP or HTTPS profile over a LAN or VPN. The model provider needs no route to your home. If the runner cannot reach the server, send a `.meow.json` file instead. No relay or inbound connection to the runner.

**Try it on one machine.** Run these commands in the unpacked kit (in a source checkout substitute `./target/release/meowlights`). Use a private directory. The default `127.0.0.1:7491` is local only. Fresh installations use HTTP, which sends tokens in cleartext. On shared networks add `--tls` at initialization and restrict access with a firewall.

**Two machines.** For example: `server init --listen 0.0.0.0:7491 --endpoint 192.168.1.20:7491 --tls`. `--listen` binds the socket. `--endpoint` supplies the address for invitations, health checks, mDNS and the certificate. It defaults to the bind address, or `127.0.0.1` on the same port for a wildcard. Pick an address reachable from the clients and server. YAML at startup overrides the bind address, not the address in profiles.

**Upgrading from 0.10.** Skip `init`. Existing TLS state and pinned profiles stay on HTTPS. There is no automatic fallback to HTTP. New HTTP profiles explicitly store `certificate: null`.

```sh
./meowlights server init --state .meowlights-server
./meowlights server invite --state .meowlights-server --role author -o editor.meow-invite
./meowlights server run --state .meowlights-server --allow examples/winter.meow.json
```

**On the runner**, use another terminal. Transfer the invitation securely; it carries a one-use secret and, for HTTPS, the server certificate. Pair within ten minutes. Keep the grant ID printed by `invite`. Use the JSON below in place of the [local MCP entry](agents.md), substituting absolute paths. Give each agent its own profile and workspace.

```sh
./meowlights pair editor.meow-invite --profile home.meow-profile
./meowlights remote --profile home.meow-profile status
./meowlights remote --profile home.meow-profile push examples/winter.meow.json
./meowlights remote --profile home.meow-profile list
```

```json
{"command":"/absolute/path/to/meowlights","args":["mcp","--workspace","/private/work","--profile","/private/home.meow-profile"]}
```

The revision library is available before the first device is registered. You can pull and read projects, and publish with write access. Reconnect MCP after registration to preview against the new map.

The top-level `status` field `management` distinguishes `static` (including rigs), `devices` and `config`. MCP uses this mode and the paired role to select tools. For older servers with named outputs and no YAML status, an operator session checks the saved device list without network discovery.

- `reader` (default) adds `player_status`, `list_projects` and `pull_project`. Paired clients receive the target coordinates, not the controller profile. The runner renders locally. Reconnect MCP after server changes.
- `lights` is a separate, UID-scoped role for Home Assistant, not an operator or reader.
- `author` adds `push_project`. A push shares **all source assets** with every reader as an immutable revision. It does not execute, approve, install or start anything. Try: *Pull the listed revision, add a warm amber finale, show the MP4, then wait for permission to push.*
- `operator` also gets `play_project`, `play_effects` and `stop_player`. In static mode the server approves trusted portable projects (`--allow FILE`) and local scores (`--allow-show FILE`) at startup; both flags are repeatable, up to 32 approvals total. Approval exposes metadata, not source. To approve a draft, pull it with `remote --profile PROFILE pull REV -o NEW_FILE`, review it offline and restart with the reviewed file. Automatic playback is off by default.

**Playback:** check `status` for `live`, `approved`, `instance` and the target. Run `remote --profile PROFILE play REV --instance INSTANCE` only on an idle player. `starting` is not success: check for `playing` and increasing `frames`. Disconnecting does not stop the loop. Use `remote --profile PROFILE stop SESSION` and verify `idle`. A new boot invalidates old instance IDs. In single-player mode `server run` is simulated unless the owner supplies **both** `--map MAP --device PIN` alongside approval. One player controls one device; see the [transport limitations](playback.md). Ctrl+C attempts restoration; check the controller on failure.

**Privacy:** keep server state, invitations and profiles out of Git, chat and shared folders. Protect them with OS permissions (private ACLs on Windows). The profile is a bearer credential until revoked. On the server, `server revoke --state .meowlights-server GRANT_ID` invalidates the invite/profile and signals any session started by it to stop. It does not erase downloaded copies. If pairing fails after redemption, revoke and issue a new invitation.

## Play effects once

On a **playing** output (including `follow_rt`), an operator can call MCP `play_effects` or POST `/v1/targets/{id}/play_effects` (`/v1/play_effects` for an unnamed player). Pass `target` separately in MCP for a named output. Take both IDs and `playable_effects` from that output's current status:

```json
{"instance":"INSTANCE","session":"SESSION","effects":[{"effect":"top","seconds":12},{"effect":"relay","seconds":12,"seed":42}]}
```

Only unambiguous Lua/WASM scene stems in the **active approval** qualify. No arbitrary paths, drafts, unused assets, recordings or transitions. Only the selected output changes. Each entry starts at time zero with a hard cut. Omit `seed` for a fresh unsigned 32-bit value per entry; zero is explicit. The response echoes `session`, total `seconds` and the resolved `effects` array for replay.

One list at a time: 1–16 entries, positive whole seconds, ≤120 s total, ≤24 MiB of frames and an 8 s render budget. Preparation happens before any frame is replaced. Success requires the first frame to be sent (simulated on virtual outputs); it does not confirm UDP delivery. A malformed body returns 400, an unauthorized role 403, a stale, busy or invalid request 409. Verify `effects_busy` then its return to false in the same session. The underlying clock keeps running. After the list or operator revocation, the current base frame returns. Stopping the session or leaving RT discards the list; it never restarts the controller or edits a playlist. `stop_player` stops the **whole session**, not just the list.

## Streaming playback

In every server mode, approval keeps an immutable snapshot of the score and assets. It briefly tests each effect and transition and fully validates recorded clips; it does not render the whole loop. `approved` entries report `streaming: true`, `prefetch_frames`, `format`, `frames`, `fps`, `seconds` and projected `wire_bytes`, plus the map and applicable source identifiers. They omit `wire_sha256` and loop analysis. Use [offline rendering](playback.md) for a full check and frame hash.

A background worker fills a bounded frame buffer; it does not talk to the device. The sender follows the playback clock, repeats the last good frame on underrun and discards stale frames instead of falling behind. Playback can exceed 64 MiB in projected frame bytes: the shared 128 MiB approval budget counts assets and buffers, not full cycles. The duration limit is unchanged. The default prefetch is 2 seconds in all modes; override it with [`server.prefetch`](config.md#connect-an-installation) in YAML mode.

The server logs and counts runtime errors. If a transition fails, it tries the incoming scene without the transition. If a scene fails, the next working scene fills its remaining time without shifting the rest of the show. The failed scene stays disabled for the session unless it uses `seed: iteration`, in which case it can run again on the next lap. Playback ends if no scene can render.

## Find lights and assign a playlist

**On the same LAN, no agent.** `device discover` asks compatible Twinkly RGBW controllers to identify themselves. It does not log in or change the lights. Pick one UID (or a unique exact name) from the result and substitute it for `DEVICE_UID`. For a **new** private state directory:

```sh
./meowlights device discover
./meowlights server init --state ./lights-state
./meowlights device add DEVICE_UID --id fir --state ./lights-state
./meowlights device assign fir --show examples/relay-fir.json --state ./lights-state
./meowlights device list --state ./lights-state
./meowlights server run --state ./lights-state --manage-devices
```

`add` checks identity and firmware and captures a stable layout when available. It never reads or creates an onboard playlist. `device list` reports `surface`:

- `2d` / `3d`: camera map.
- `linear`: factory wire order, not measured positions. Procedural effects see a horizontal strip (`u` from 0 to 1, `x = 2u − 1`, `y = 0.5`, `z = 0`). A recording for a camera map cannot be replayed as a strip.
- `unmapped`: no coordinates (empty array or HTTP 404). Use XLED without a YAML playlist. Playback and map-based tools are unavailable. A malformed or changing map is an error, not an empty layout.

An `unmapped` output with a YAML playlist still serves XLED. The server blocks its playback and that of its sync peers, lists their IDs in `config.playback_blocked` in status, and leaves other groups running.

To adopt the first camera map, remove the device's playlist, follow and sync settings, stop the server, map it in Twinkly, then run `./meowlights device capture-layout fir --state ./lights-state --config ./meowlights.yaml` locally. Use the registry ID and the actual server YAML: assignments are checked by controller UID, even under another name. Use `--managed` instead of `--config` only for registry-only installations. Review the map before assigning playback again. `refresh` only updates the address and name.

Back up `devices.json` before upgrading: older servers cannot read new enrollments. **Upgrade connected MCP and authoring clients before enrolling a linear or unmapped device.** Older clients fetch every map at startup and can fail to connect to the entire rig. Reconnect after layout changes.

`follow_rt` streams only in externally selected RT. It never chooses a fallback. Only temporary takeover (manual play or `follow_playlist`) needs an active onboard playlist. The player snapshots its ID, ordered entries and selection at takeover, and checks the playlist before restoring. Existing playlist pins still apply.

Do not enroll a controller already in use by another player. `fir` is your own local ID. `assign` approves one loop, **not** a command to play it. Local `--show` reads trusted files on the server host; keep them accessible there. Reassign after editing the playlist or its assets. Nothing is uploaded to the controller’s movie library.

**From another computer.** Start a **separate fresh** managed setup or skip `add` if `fir` already exists. Pair as `operator` using the steps above. With `--profile`, discovery runs on the **server’s LAN**. Use the revision returned by `push` in place of `REV`:

```sh
./meowlights device discover --profile home.meow-profile
./meowlights device add DEVICE_UID --id fir --profile home.meow-profile
./meowlights remote --profile home.meow-profile push examples/winter.meow.json
./meowlights device assign fir REV --profile home.meow-profile
./meowlights device list --profile home.meow-profile
./meowlights remote --profile home.meow-profile --target fir status
```

Use the [named playback commands](#multiple-devices-one-library) below. Add `--follow-playlist` to **assign** only to opt into automatic playback on the next OFF → stable playlist transition. Reassign without it to return to manual operation. If DHCP changes the address, run `device refresh fir --profile home.meow-profile`; the UID must still match. If broadcasts cannot reach the lights, choose a local adapter with `--interface` or a known private IP with `--address` on the local command. For remote discovery only the server owner can set `--discovery-interface` or `--discovery-address` at startup.

**Server discovery is separate.** With a private LAN endpoint on a local interface, add `--advertise Studio` to `server run`. On the client, `./meowlights server discover` lists mDNS announcements on the local link. An announcement is not an identity: still pair using a trusted invitation. No public registration, automatic pairing or background search for lights.

**Trust and state.** `--manage-devices` replaces static flags such as `--rig` and `--allow`. Only enable it if you trust **every operator** to enroll devices and approve published revisions. Connected operators use `discover_devices`, `add_device`, `list_devices`, `refresh_device` and `assign_playlist` over MCP. Reconnect to load newly added geometry. Remote clients cannot provide a filesystem path or direct discovery at an arbitrary IP.

The private `devices.json` in server state stores pins, layouts, assignments and the last managed server's `--fps` (initially 30). Local assignments use that rate to check the memory budget for assets and buffers. The CLI and server replace the file atomically. The server checks for changes every second. A running session keeps its old show until it ends. A busy controller stays `pending` without blocking unrelated devices; check `device list --profile PROFILE` and `status` for the new approval and instance. Bad edits do not replace a working show. For synchronized tracks use the static `--rig` mode instead.

### Where state lives

Without `--state`, `server run` uses the user’s server directory and initializes a missing one for HTTP at the YAML address or `127.0.0.1:7491`. On Linux the defaults are `$XDG_STATE_HOME/meowlights/server` (normally `~/.local/state/meowlights/server`) and `$XDG_DATA_HOME/meowlights/workspace` for MCP (normally `~/.local/share/meowlights/workspace`). On macOS and Windows the same suffixes live under Application Support and Local AppData respectively. Explicit `--state` and `--workspace` still win.

Set `MEOWLIGHTS_DATA_DIR` to an absolute installation root for server `state/` and controller locks in `controllers/`. Docker sets it to `/data`. Without it, Linux locks live under `~/.local/state/meowlights/controllers`, independent of XDG and `--state`. All processes driving the same lights must share a lock directory. Stop and disable older players before upgrading and regenerate pending upload plans. Locks in `~/.meowlights` are no longer read. Never remove lock directories while a player is running.

## Local shows and automatic playback

`--allow-show show.json` reads a trusted [file score](playback.md) and its local assets **once**, not on each loop. In `status`, find `source: "local_show"`; its `revision` is the offline `score_sha256`. Check that identifier, fps and the target geometry against your offline review. Compare `map_sha256` only for identical map encodings. Edits take effect only after a restart. No client can supply a server path. A local score is not a downloadable project.

**The following command can drive real lights.** Stop every other player first. Use a private device pin and the original map. The controller lock directory must be writable. Mount the trusted files read-only, separate from writable server state.

```sh
./meowlights server run --state .meowlights-server --map tree.json --device device.json \
  --allow-show show.json --fps 30 --follow-playlist
```

Use exactly one `--allow-show` and no `--allow` with this flag. Your existing automation still controls power and selects the onboard playlist. MeowLights waits until it observes `off` and then a stable `playlist` for three seconds within the first 15 seconds after power-on. Starting the server with the lights already on does not take control. `following` describes the policy, not playback: check `state` and increasing `frames`. Manual mode changes win. Operators cannot start another show while following; stopping the active session does not disable the policy. A new off/on cycle can start the next session. A crash or loss of connectivity may prevent restoration.

Home Assistant can invalidate the session as it turns the lights on. After a single `401` immediately following `off`, the server rechecks the controller identity and signs in again. It must see `playlist` within two seconds of the last `off`, then observe the full three seconds of stability. A second failure, loss of contact or session expiry during stabilization or preflight requires a fresh off/on cycle.

If the original playlist selection cannot be restored, `state: failed` and `meowlights_failed 1` remain visible while waiting, even if the mode reads `playlist`. Check the selection manually. The server does not retry the write and exits with an error on shutdown unless a new session takes over or confirms restoration.

### follow_rt

With [`follow_rt: true`](config.md#choose-an-automatic-playback-policy), MeowLights starts the assigned playlist if the controller is already in `rt` at startup or enters `rt` later. Before sending frames, it checks the controller against the enrolled pin, including identity, firmware and map. Use only one RT sender per device: `rt` does not identify the sender, and MeowLights cannot tell whether another sender is active.

Leaving `rt` (including switching to `off`) ends the stream. MeowLights does not write or restore the controller mode or onboard playlist under this policy. The controller may leave `rt` on its own if it receives no frames.

During an active stream, transient `led/mode` read failures (connection errors, timeouts, HTTP 408, 502, 503 or 504) open a 10-second retry window. UDP continues on the same clock. Checks back off from 100 ms to 1 s. A confirmed exit from `rt` stops the stream. If the window expires, the stream stops; only a fresh `rt` observation and a successful controller and map check can start a new session. This recovery does not apply to a failed startup or an explicit stop.

Status shows `following: true` and `follow_rt: true` even while idle. Stopping the exact session does not disable following: MeowLights waits until it sees a non-`rt` mode and then `rt` again. The `follow_playlist` policy still waits for its own `off` → stable `playlist` edge.

Use the [native Home Assistant component](home-assistant.md) with a dedicated `lights` invitation over HTTPS. The alternative below uses the built-in Twinkly integration.

To keep Home Assistant polling from invalidating the playback token, connect the built-in Twinkly integration through the [XLED Bridge](xled-bridge.md). Use one HTTP port per device on a trusted network.

Example Home Assistant action to select `rt` (replace the example entity with your controller's mode selector):

```yaml
action: select.select_option
target:
  entity_id: select.example_twinkly_mode
data:
  option: rt
```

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
- Omit `sync` for independent playback. Use the same `sync` name (same syntax as IDs) on two or more outputs with exactly one approved cycle each and the same duration. The first active track starts a shared clock; late arrivals render at its current phase without replaying earlier frames. Use [stateless effects](effects.md) for consistent output when joining or skipping slots. The last exit resets the clock. This aligns frame selection, not network delivery. Starting one track **never** starts its peers.
- **Real lights:** a `device` pin path requires the actual saved map and approval. Never reuse a controller or its endpoints. `follow_playlist: true` enables the policy above for that output alone. Check `live`, not `target.simulated`: a supplied map does not enable hardware.
- Roles cover **all** outputs. The library is shared; approvals, sessions and instance IDs are not. In one connected MCP process call `list_targets`, then pass `target` for layout, rendering and control. `player_status` without a target lists all players. Prometheus adds a `target` label to player metrics; library size and snapshot time remain global.

## Docker · Linux x86_64 / ARM64

The server image includes Winter, not FFmpeg or a compiler. On Linux, run as a non-root user. This example uses host networking to avoid port publishing and binds **only 127.0.0.1:7491**. Do not forward it. For subsequent starts skip `init`. For offline use download `meowlights-<version>-docker-linux.tar` from the release. Load this dual-platform OCI archive with `docker load -i FILE` using Docker’s containerd image store.

```sh
image=ghcr.io/khmm12/meowlights:0.17.0
mkdir -m 700 lights-data
run_lights() {
  docker run --rm --network host --read-only --cap-drop ALL \
    --user "$(id -u):$(id -g)" -v "$PWD/lights-data:/data" "$image" "$@"
}
run_lights server init
run_lights server run --allow examples/winter.meow.json
```

In another terminal use `./meowlights server health --state lights-data/state` with the native kit. This checks the server endpoint, not a controller. Use the same state path for invitations. Keep this directory private and outside the source tree.

## Prometheus

`GET /metrics` returns 404 by default. Use `server.metrics: true` in YAML or `server run --metrics` without YAML. Metrics are unauthenticated on the same port and scheme as the API. Restrict access with a firewall. For HTTPS, convert the `certificate` in `endpoint.json` (base64 DER) to PEM for `tls_config.ca_file`.

On upgrade, replace the old `metrics: {enabled: true, peer: ...}` mapping with `metrics: true`. The `--metrics-peer` and `--metrics-dir` options are gone. Scrape the server directly and remove the old textfile from node_exporter.

`meowlights_following` indicates automatic playback policy, not an active stream. `meowlights_live` means a device was configured, not that it is connected. `rate(meowlights_frames_total[2m])` counts completed frame callbacks, including simulation, not UDP delivery. Compare with `meowlights_target_fps` during playback and inspect `meowlights_skipped_frames_total` and `meowlights_playback_failures_total`. Counters reset on process restart.

Streaming metrics carry a `target` label:

- `meowlights_buffer_fill_ratio`: frame buffer occupancy, from 0 to 1.
- `meowlights_buffer_underruns_total`: playback slots that had no fresh frame ready.
- `meowlights_render_duration_seconds`: time to render the last frame, not an average.
- `meowlights_render_errors_total`: runtime render errors, including those recovered by skipping a scene.

The per-target `meowlights_reauthentications_total` counter counts verified replacement logins during playback and idle monitoring, excluding the first login on each connection. A single token expiry after a successful idle check is normally silent. Failed renewals and expiries during playlist stabilization are logged.
