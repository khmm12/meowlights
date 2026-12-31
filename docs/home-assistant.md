[← Server](server.md) · [Русский](home-assistant.ru.md)

# Home Assistant over private HTTPS

Install the custom component from the **same revision** as the server. Stock 0.17.0 does not have this API. Check `server invite --help` for `--uid`. HA talks to one server, never to the individual controllers. No XLED listener, DHCP discovery, MCP profile or Twinkly account is required. Only MeowLights needs a controller login.

## Connect

1. Start a [private TLS server](server.md) with named physical outputs and an endpoint reachable from HA. Keep existing TLS state; do not reinitialize it. YAML `--read-only` protects configuration, not the lights. A virtual rehearsal is not a lamp.
2. Extract the `meowlights-<version>-home-assistant.zip` [release archive](https://github.com/khmm12/meowlights/releases) into your HA config directory, or copy `custom_components/meowlights` there from the matching source tree. Restart HA. Start with one previously unmanaged light. Do not have a second integration polling the same controller.
3. On the server, replace each placeholder with an exact controller UID from `device list --state .meowlights-server`. Give HA only the lights it needs; remove the second `--uid` for a single device.

```sh
./meowlights server invite --state .meowlights-server --role lights \
  --uid FIRST_CONTROLLER_UID --uid SECOND_CONTROLLER_UID -o ha.meow-invite
```

4. In **Settings → Devices & services → Add integration → MeowLights**, paste the invitation JSON within ten minutes. Transfer it privately: it contains the one-use secret and the certificate to pin. Keep the grant ID, delete the invitation after use and protect HA backups. Use one entry per server. For a changed TLS identity or expired access, use a fresh invitation for the same server. Never bypass TLS. Revoke obsolete grants on the server: `./meowlights server revoke --state .meowlights-server GRANT_ID`.

`lights` is a separate role. It can read a filtered snapshot (`POST /v1/lights`), change a scoped output (`POST /v1/targets/{id}/light`) and play one-shot lists in a running session. It cannot read project sources, publish, enroll, edit YAML or issue general player start/stop commands. A rename retains the controller UID. An old instance or mismatched UID cannot address its replacement.

If pairing succeeds but the first poll fails, submit the same JSON again in the open form. Only the read is retried. Closing the flow discards its temporary credential; use a new invitation afterwards.

## Control

Keep the HA and server clocks synchronized. A light is unavailable if its observation is missing or differs from the current time by more than 30 seconds. When the server IP changes, reconfigure the existing entry with a fresh invitation instead of deleting it.

- Select a power-on mode **before** ordinary turn-on, or pass `effect` to `light.turn_on`: `effect` for the controller's built-in effect, `color` for static RGBW, `rt` for the approved MeowLights show. Changing the preference does not switch the lamp. Brightness alone preserves the current mode of a lit lamp. `light.turn_off` selects `off`. Player `idle` is not a power reading.
- `unmapped` supports basic control; `linear` describes LED order, not a camera map. `rt` requires usable geometry, an approved playlist and a ready `follow_rt` owner. Selecting it waits for an advancing frame counter in one session, not a UDP delivery receipt. A manual exit ends streaming. Polling does not select a mode.
- If a command times out, inspect actual state before deciding what to do. A composite command can succeed partially. Never blindly replay a write.
- Renaming a target during a show retains the old route until playback ends. Reads and explicit OFF remain available. Once the session ends, the new route takes over without replacing the entity.

### One-shot list

Use a running session, the real light entity ID and approved effect names. Here both items use `wave`; omitted seed varies, zero is fixed.

```yaml
action: meowlights.play_effects
target:
  entity_id: light.kitchen_curtain
data:
  effects:
    - effect: wave
      seconds: 12
    - effect: wave
      seconds: 12
      seed: 0
```

One request, in order, repeats allowed. The server enforces 1–16 items, positive whole seconds, at most 120 s total and 24 MiB of frames. The underlying show continues; the list never replaces the assignment or powers on a lamp. See [playback](playback.md).

## Migration and rollback

Record entity and device references in groups, dashboards, scenes and automations first. Disable (do not delete) the old Twinkly entry before switching a controller. Check names and references in HA; device IDs do not carry across integrations. For rollback disable the new route before restoring the old entry and its references. The [XLED bridge](xled-bridge.md) remains an alternative for the built-in integration.
