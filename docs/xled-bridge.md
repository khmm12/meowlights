[← Development](development.md) · [Русский](xled-bridge.ru.md)

# XLED Bridge

**Experimental since 0.14.0.** Keep the built-in Twinkly integration in Home Assistant (HA), including polling and light controls during playback. Upgrade the server before adding `xled` to YAML. Remove the block before rolling back to 0.13.

[A successful verify](https://xled-docs.readthedocs.io/en/latest/rest_api.html#verify) invalidates the controller’s previous token. Until the RT monitor detects a 401 and finishes a new login, the sender keeps streaming UDP with the old token. The sent frame counter still advances. Faster polling would only shorten the loss window.

**One owner per UID.** Only MeowLights logs into the physical controller. Each client has its own bridge session. Client login, logout, expiry and HA restarts must leave the UDP token unchanged. Another application logging directly into the controller can still interrupt playback.

## Installation and access

```yaml
version: 1
server:
  listen: "127.0.0.1:7491"
devices:
  fir:
    uid: "DEVICE-UID"
    playlist: winter
    follow_rt: true
    xled:
      listen: "192.168.1.20:7501"
```

- [YAML installations](config.md) only. Omitting `xled` preserves existing behavior. Each device has its own HTTP listener. A second string could use port 7502. The listener determines the UID. Clients cannot select an upstream target.
- Use a local IPv4 address and a fixed port. Avoid overlaps with other listeners, including the main API and wildcard binds (`0.0.0.0`). The server reserves all sockets before starting workers. A bind error prevents startup. A missing enrollment stays in `needs_enrollment` and its bridge returns 503.
- XLED runs over plaintext HTTP. Anyone who can reach the port can request a token and control the lights. Restrict network access to trusted clients. The private API’s TLS, roles and `read_only` setting do not apply. Keep `/v1`, metrics and files off this listener.

## Hot reload

The [YAML reconciler](../crates/server/src/managed/files.rs) matches listeners by address and owners by UID. Keep existing show snapshot rules. A port-only change leaves the player intact. Reuse a socket only for an exact address match.

1. Validate the entire snapshot and reserve all new addresses before serving commands on them. If any bind fails, drop the staged sockets, retain the running bindings and set `reload_failed`. Retry on the next pass even without a YAML edit.
2. Publish ready routes. On a port change, open the new listener before closing the old one. Update the host in HA manually. Disabling a bridge or removing a device revokes access through the old port immediately. Active shows continue. Release the lease once neither playback nor the bridge needs the owner.
3. Scope requests and virtual sessions to a specific route instance. On UID change revoke old tokens, reject queued commands and never redirect an accepted request. Even on an existing keep-alive connection, the new UID must reject the old token. Defer replacing a busy output until it is idle (`pending`), returning 503 in the meantime. Renaming an idle output with the same UID and address preserves its session.
4. Preserve physical authentication across playlist changes on the same controller. Recheck identity if the physical controller address changes. Keep `restart_required` for transitions between `0.0.0.0` and a specific IP on the same port when staging a new socket is impossible. Existing restrictions on the main API, sync groups, UID swaps between existing outputs and automatic show code remain.

## HA migration and rollback

1. Record the original host, entity IDs and current mode. Check that HA can reach the listener and MeowLights can reach the controller.
2. Choose **Reconfigure** on the existing Twinkly entry and enter `192.168.1.20:7501` without a scheme. Return the verified device’s original MAC string, UUID, name, model, profile and LED count in `gestalt`. [HA checks the MAC](https://github.com/home-assistant/core/blob/dev/homeassistant/components/twinkly/config_flow.py). Verify that entities and automations survive.
3. Block direct HTTP from HA to the controller while preserving access from MeowLights. On DHCP rediscovery HA can read the physical MAC and replace the bridge address. Check the host after an HA restart and a fresh DHCP event. A source IP rule alone cannot distinguish processes sharing an address. Verify isolation before relying on the migration.
4. To roll back, stop MeowLights, restore direct access and restore the old host on the same entry. Remove `xled` before restarting. HA loses control while the bridge is down. Automatic direct fallback would reintroduce token contention.

## Controller ownership

```text
HA → HTTP :7501 → server/xled → UID queue → twinkly::Control → Twinkly HTTP
                                                   │
                                              atomic token
                                                   ↓
                          playback clock → Sender → Twinkly UDP
```

Without the bridge, [manual playback](../crates/server/src/sessions.rs) acquires the controller for the duration of a show. The [follower](../crates/server/src/sessions/follow.rs) also holds it while idle and hands control to the [RT monitor](../crates/twinkly/src/lib.rs) during playback. With the bridge, the server retains the lease and authentication across playlist changes. In manual mode the idle owner waits for commands without starting a show. Holding the lease prevents concurrent local movie uploads even while idle.

- A separate Axum router in `server/xled` validates the session and body, submits a typed operation and awaits a `oneshot` reply. The `twinkly` driver implements device operations. Keep HTTP serving and HA details outside the driver. Reuse existing dependencies and leave the private MeowLights protocol unchanged.
- Use one bounded queue per UID. Wake the owner on arrival. The idle owner and the active monitor service the queue in their respective phases using the same `Control`. Give due mode checks priority, taking one command at a time with bounded I/O between checks. Hold no player lock across HTTP. The UDP sender never waits on the queue.
- Normal polls preserve the queue. At handoff between idle and playback, the outgoing handler cancels remaining jobs. Reads wait up to 5 seconds for execution to start, including time in the queue so HA can refresh while the controller acknowledges the first RT frame. Writes wait up to 750 ms. Exceeding either limit returns 503. The overall device operation timeout is 7 seconds. A timeout cannot cancel a write already sent to the device.
- Preserve the [retry policy](../crates/twinkly/src/control.rs). On a physical 401 only the owner may verify the UID and renew the session in a permitted phase. Retry an eligible GET once. Never replay a POST, even if its outcome is unknown. Reconcile on the next read. An upstream failure leaves the HA session valid.

| Action | Expected result |
|---|---|
| HA selects `rt` | Acknowledge the mode write. With [follow_rt](server.md#follow_rt), a new RT observation can start the show at entry or after a monitor outage. The mode acknowledgment does not guarantee a first frame. |
| HA changes brightness during RT | Keep the current show, token and mode. |
| HA selects `off`, `movie`, `color` or someone presses the button | On leaving RT, read back the mode and deliver the confirmed change to the existing `Yield::Override` logic. Stop streaming without restoring over the user’s selection. |
| `follow_playlist` or manual control | Preserve existing start conditions. Entering `rt` alone does not authorize playback. |

## XLED v1 contract

Target the [HA coordinator](https://github.com/home-assistant/core/blob/dev/homeassistant/components/twinkly/coordinator.py) and [ttls 1.11.1](https://pypi.org/project/ttls/1.11.1/). All paths below use the `/xled/v1/` prefix. Successful replies contain JSON with `code: 1000`. Preserve the response fields expected by the client.

| Method and path | Behavior |
|---|---|
| GET `gestalt` | Public, verified device details only. |
| POST `login` | Validate a 32-byte Base64-encoded challenge. Locally issue a random `authentication_token` and `authentication_token_expires_in` in seconds. |
| POST `verify`, `logout` | Use `X-Auth-Token`. Accept the empty JSON object sent by ttls. Activate or remove only that session. |
| GET `fw/version`, `movies` | Firmware version and built-in movie IDs and names. |
| GET/POST `led/mode`, `led/out/brightness` | Built-in selector modes, absolute brightness 1–100. Preserve brightness `mode` and `value`. |
| GET/POST `led/color`, `movies/current` | RGBW components 0–255 and an existing movie ID. Movie selection and mode changes are separate requests. |

Bound in-memory sessions per listener and pending logins separately. Before verification, allow a token only for verification and logout. Keep tokens and request bodies out of logs. Limit body size and request duration. Return 401 for invalid client tokens, 400 for invalid input, 503 for overload, and 502 or 504 for device failures. Never forward arbitrary paths, headers or bodies. Exclude frame and movie uploads, resets and network configuration.

[Below firmware 2.7.1](https://github.com/home-assistant/core/blob/dev/homeassistant/components/twinkly/const.py), [HA sets a color by uploading a single-frame movie](https://github.com/home-assistant/core/blob/dev/homeassistant/components/twinkly/light.py). This operation is outside 0.14. Preserve the actual firmware version.

## Acceptance

1. The [bridge test](../tests/xled.py) extends the loopback controller. At 30 FPS, have two ttls clients repeat HA polls, log in, log out and lose their virtual tokens. From cold start through stable playback expect one physical login, zero reauthentications and zero UDP frames with stale or mixed tokens. Compare accepted frame intervals against a run without HA.
2. Separately inject a physical 401, a write timeout, queue saturation, shutdown and snapshot replacement. Check read recovery, absence of duplicate writes and preservation of user overrides. Test two UIDs, cross-port token rejection and denied paths.
3. Move the listener, disable and re-enable the bridge during RT. Check that the playback session and physical login count stay unchanged. Occupy one of two new ports, verify rollback of both and retry after release. Change UID on the same port and test an old token, a keep-alive connection and a queued write.
4. On hardware with stock HA, exercise `off → rt → brightness → movie → rt → off`, the physical button, HA restart and DHCP. Observe several 30-second polls. Check the host, entities, smooth playback and `meowlights_reauthentications_total`. Exercise rollback separately.

Run the real ttls client against the loopback controller as follows. Testing HA with physical hardware remains a separate step.

```sh
cargo build --locked
uv run --no-project --python 3.13 --with ttls==1.11.1 python tests/xled.py target/debug/meowlights
```

## Possible extension in 0.15

[HA displays an active effect only in movie mode](https://github.com/home-assistant/core/blob/dev/homeassistant/components/twinkly/light.py). Listing extra names alone cannot achieve this. A virtual movie needs per-client selection between `movies/current` and `led/mode`, a stable ID mapped to an approved playlist without colliding with physical IDs, and a client-visible `movie` mode only once the corresponding show starts. The monitor must still observe physical `rt`. Clear virtual state on external override. In 0.14 expose the real mode and catalog unchanged.
