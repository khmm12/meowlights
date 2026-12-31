"""HA Core → actual MeowLights over pinned HTTPS → two simulated Twinkly controllers."""

import asyncio
import socket
import sys
from pathlib import Path

from ha_core import (
    COMPONENT,
    DOMAIN,
    assert_identities,
    call,
    checked_entry,
    data_entry_flow,
    device_entity,
    entities,
    flow,
    home,
    refresh,
    rejected,
    state,
)


async def exercise(config, invitation, fir, strip, path):
    async with home(config, COMPONENT) as hass:
        result = await flow(hass, invitation)
        assert result["type"] == data_entry_flow.FlowResultType.CREATE_ENTRY, (
            result["type"],
            result.get("errors"),
        )
        entry = checked_entry(hass)
        entry_id = entry.entry_id
        lamps = entities(hass, entry, "light")
        assert len(lamps) == 2
        (main,) = (i for i in lamps if "rt" in state(hass, i).attributes["effect_list"])
        (peer,) = (i for i in lamps if i != main)
        sensor = device_entity(hass, entry, main, "sensor")
        preference = device_entity(hass, entry, main, "select")
        assert all(state(hass, item).state == "off" for item in lamps)
        logins = fir.sessions, strip.sessions
        await rejected(call(hass, main, "turn_on"))
        await call(hass, preference, "select_option", option="rt")
        assert not fir.writes and not strip.writes
        await asyncio.gather(
            call(hass, main, "turn_on"),
            call(hass, peer, "turn_on", rgbw_color=[13, 14, 15, 16]),
        )
        await refresh(hass, main)
        assert fir.mode == "rt" and fir.frames and strip.mode == "color"
        assert state(hass, sensor).state == "playing"
        assert tuple(state(hass, peer).attributes["rgbw_color"]) == (13, 14, 15, 16)
        await call(hass, main, "turn_on", brightness=153)
        assert fir.mode == "rt" and fir.values["led/out/brightness"]["value"] == 60
        cues = [{"effect": "red", "seconds": 1}, {"effect": "blue", "seconds": 1, "seed": 0}]
        response = await call(
            hass, main, "play_effects", domain=DOMAIN, response=True, effects=cues
        )
        accepted = response.get(main.entity_id, response)
        assert (
            accepted["effects"][1] == cues[1] and type(accepted["effects"][0]["seed"]) is int
        )
        sent = len(fir.frames)
        strip.offline = True
        await refresh(hass, main)
        assert state(hass, peer).state == "unavailable" and state(hass, main).state == "on"
        strip.offline = False
        await asyncio.sleep(2.2)
        await refresh(hass, main)
        actual = entry.runtime_data.data["fixture"]
        assert actual.session == accepted["session"] and not actual.effects_busy
        assert len(fir.frames) > sent and (fir.sessions, strip.sessions) == logins
        assert not fir.playlist_reads and not strip.playlist_reads
        print(
            "PASS real HA → TLS API → two owners: RT frames, RGBW, brightness, cues, auto-return, isolated outage, no second login"
        )
        fir.mode = "effect"
        async with asyncio.timeout(6):
            while state(hass, sensor).state != "idle":
                await asyncio.sleep(0.2)
                await refresh(hass, main)
        assert fir.mode == "effect" and state(hass, main).state == "on"
        await call(hass, main, "turn_off")
        await call(hass, peer, "turn_off")
        assert fir.mode == strip.mode == "off"
        before = list(fir.writes), list(strip.writes)
        original = await asyncio.to_thread(path.read_text)
        await asyncio.to_thread(path.write_text, original.replace("  strip:", "  renamed:"))
        async with asyncio.timeout(6):
            while entry.runtime_data.data["strip"].id != "renamed":
                await asyncio.sleep(0.2)
                await refresh(hass, main)
        assert_identities(hass, entry, lamps)
        assert (fir.sessions, strip.sessions) == logins, (
            "rename",
            logins,
            fir.sessions,
            strip.sessions,
        )
        assert await hass.config_entries.async_reload(entry_id)
        await hass.async_block_till_done()
        assert_identities(hass, checked_entry(hass, entry_id), lamps)
    async with home(config) as hass:
        assert_identities(hass, checked_entry(hass, entry_id), lamps)
        assert state(hass, preference).state == "rt" and state(hass, main).state == "off"
        assert (fir.writes, strip.writes) == before
        assert (fir.sessions, strip.sessions) == logins
        await call(hass, peer, "turn_on", effect="effect")
        assert strip.mode == "effect" and fir.mode == "off"
        await call(hass, peer, "turn_off")
        print(
            "PASS manual exit, explicit OFF, YAML rename and HA restart: same entities, restored preference, no unsolicited writes"
        )
        # A renamed, still-streaming controller must remain switchable even
        # without an XLED listener. The new name is adopted only after OFF.
        await call(hass, main, "turn_on")
        assert fir.mode == "rt" and state(hass, sensor).state == "playing"
        current = await asyncio.to_thread(path.read_text)
        await asyncio.to_thread(path.write_text, current.replace("  fir:", "  tree:"))
        entry = checked_entry(hass, entry_id)
        async with asyncio.timeout(8):
            while entry.runtime_data.data["fixture"].can_show:
                await asyncio.sleep(0.2)
                await refresh(hass, main)
        assert state(hass, main).state == "on" and fir.mode == "rt"
        await call(hass, main, "turn_off")
        async with asyncio.timeout(8):
            while entry.runtime_data.data["fixture"].id != "tree":
                await asyncio.sleep(0.2)
                await refresh(hass, main)
        assert state(hass, main).state == fir.mode == "off"
        assert_identities(hass, entry, lamps)
        assert (fir.sessions, strip.sessions) == logins
        print("PASS active RT rename → explicit OFF via HA → same owner and entity")


def main():
    if {name for _, name in socket.if_nameindex()} != {"lo"} or len(sys.argv) != 2:
        raise SystemExit("run in loopback-only netns with the candidate binary path")
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tests"))
    from lights import installation, invite

    with installation() as (cli, args, fir, strip), cli.server(*args):
        invitation = invite(cli, "fixture", "strip")
        asyncio.run(exercise(cli.root / "ha", invitation, fir, strip, args[1]))


if __name__ == "__main__":
    main()
