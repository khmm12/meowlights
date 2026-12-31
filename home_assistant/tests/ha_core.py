#!/usr/bin/env python3
"""Exercise the custom integration on real HA Core, in a loopback-only namespace."""

import argparse
import asyncio
import base64
import json
import logging
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time
from contextlib import asynccontextmanager
from copy import deepcopy
from hashlib import sha256
from pathlib import Path
from unittest.mock import patch

import aiohttp
import probatio as vol
from aiohttp import web
from homeassistant import bootstrap, config_entries, data_entry_flow, loader
from homeassistant.components.zeroconf import async_get_async_zeroconf
from homeassistant.core import HomeAssistant
from homeassistant.core_config import async_process_ha_core_config
from homeassistant.exceptions import HomeAssistantError
from homeassistant.helpers import entity_registry as er
from homeassistant.helpers.entity_component import DATA_INSTANCES
from homeassistant.setup import async_setup_component

DOMAIN = "meowlights"
LOOPBACK = "127.0.0.1"
COMPONENT = Path(__file__).resolve().parents[2] / "custom_components" / DOMAIN
SERVER_ID = "a" * 64
UID = "AA:01:02:03:04:05"
PEER = "BB:01:02:03:04:05"
REPLACEMENT = "CC:01:02:03:04:05"
LIGHT = "/v1/targets/curtain/light"
PLAY = "/v1/targets/curtain/play_effects"


def light(uid, name, instance, **overrides):
    return {
        "device_id": uid,
        "id": name,
        "instance": instance,
        "available": True,
        "surface": "2d",
        "can_show": True,
        "state": "idle",
        "session": None,
        "frames": 0,
        "effects_busy": False,
        "playable_effects": [],
        "mode": "off",
        "brightness": 40,
        "rgbw": [1, 2, 3, 4],
        "observed_at": int(time.time()),
        **overrides,
    }


def make_certificate(directory, name):
    cert = directory / f"{name}.pem"
    key = directory / f"{name}.key"
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=MeowLights loopback fixture",
            "-addext",
            f"subjectAltName=IP:{LOOPBACK}",
            "-keyout",
            str(key),
            "-out",
            str(cert),
        ],
        check=True,
        capture_output=True,
        timeout=10,
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    return context, ssl.PEM_cert_to_DER_cert(cert.read_text())


def valid_effects(effects):
    return (
        isinstance(effects, list)
        and 1 <= len(effects) <= 16
        and all(
            isinstance(cue, dict)
            and {"effect", "seconds"} <= cue.keys() <= {"effect", "seconds", "seed"}
            and isinstance(cue["effect"], str)
            and type(cue["seconds"]) is int
            and 1 <= cue["seconds"] <= 120
            and ("seed" not in cue or type(cue["seed"]) is int and 0 <= cue["seed"] < 2**32)
            for cue in effects
        )
        and sum(cue["seconds"] for cue in effects) <= 120
    )


class Stub:
    """Strict loopback HTTPS fixture; logs request paths and bodies, never headers."""

    def __init__(self, directory):
        self.context, self.der = make_certificate(directory, "correct")
        _, self.other_der = make_certificate(directory, "wrong")
        self.server_id = SERVER_ID
        self.targets = {
            UID: light(UID, "curtain", "curtain-1"),
            PEER: light(
                PEER, "peer", "peer-1", surface="unmapped", can_show=False, mode="effect"
            ),
        }
        self.calls = []
        self.pending = {}
        self.tokens = {}
        self.snap_status = 200
        self.fail_next_write = None

    def invitation(self, *, bad_pin=False):
        sequence = len(self.pending) + len(self.tokens) + 1
        credential_id = f"{sequence:064x}"
        secret = f"{sequence + 100:064x}"
        self.pending[credential_id] = secret
        return {
            "endpoint": {
                "listen": self.address,
                "certificate": base64.b64encode(
                    self.other_der if bad_pin else self.der
                ).decode(),
            },
            "id": credential_id,
            "token": secret,
        }

    def writes(self):
        return [(path, body) for path, body in self.calls if path.startswith("/v1/targets/")]

    async def handle(self, request):
        def fail(status):
            return web.json_response(
                {"ok": False, "error": f"fixture status {status}"}, status=status
            )

        try:
            body = await request.json()
        except (ValueError, UnicodeError):
            return fail(400)
        self.calls.append((request.path, body))
        auth = request.headers.get("Authorization", "")
        if not auth.startswith("Bearer ") or "." not in auth:
            return fail(401)
        credential_id, token = auth.removeprefix("Bearer ").split(".", 1)
        if request.path == "/v1/pair":
            if body != {} or self.pending.get(credential_id) != token:
                return fail(401)
            token = f"{int(credential_id, 16) + 200:064x}"
            del self.pending[credential_id]
            self.tokens[credential_id] = token
            return web.json_response({"ok": True, "role": "lights", "token": token})
        if self.tokens.get(credential_id) != token:
            return fail(401)
        if request.path == "/v1/lights":
            if body != {}:
                return fail(400)
            if self.snap_status != 200:
                return fail(self.snap_status)
            return web.json_response(
                {
                    "ok": True,
                    "server_id": self.server_id,
                    "lights": list(self.targets.values()),
                }
            )
        parts = request.path.split("/")
        if len(parts) != 5 or parts[:3] != ["", "v1", "targets"]:
            return fail(404)
        if not isinstance(body, dict):
            return fail(400)
        target = next(
            (target for target in self.targets.values() if target["id"] == parts[3]), None
        )
        action = parts[4]
        if (
            target is None
            or body.get("instance") != target["instance"]
            or (action == "light" and body.get("device_id") != target["device_id"])
        ):
            return fail(409)
        if not target["available"]:
            return fail(503)
        if self.fail_next_write is not None:
            status, self.fail_next_write = self.fail_next_write, None
            return fail(status)
        if action == "light":
            if "expected_on" in body and body["expected_on"] != (target["mode"] != "off"):
                return fail(409)
            fields = body.keys() - {"device_id", "instance", "expected_on"}
            if not fields or not fields <= {"mode", "brightness", "rgbw"}:
                return fail(400)
            mode = body.get("mode")
            if "mode" in fields and mode not in {"off", "effect", "color", "rt"}:
                return fail(400)
            if mode == "off" and fields != {"mode"}:
                return fail(400)
            if mode == "rt" and not target["can_show"]:
                return fail(409)
            if "brightness" in fields and not 1 <= body["brightness"] <= 100:
                return fail(400)
            if "rgbw" in fields and (
                mode != "color"
                or len(body["rgbw"]) != 4
                or not all(type(value) is int and 0 <= value <= 255 for value in body["rgbw"])
            ):
                return fail(400)
            target.update({field: body[field] for field in fields})
            return web.json_response({"ok": True})
        if action == "play_effects":
            if body.keys() != {"instance", "session", "effects"} or not valid_effects(
                body["effects"]
            ):
                return fail(400)
            if (
                target["state"] != "playing"
                or target["effects_busy"]
                or target["session"] != body["session"]
            ):
                return fail(409)
            if not all(
                cue["effect"] in target["playable_effects"] for cue in body["effects"]
            ):
                return fail(400)
            return web.json_response(
                {
                    "ok": True,
                    "session": target["session"],
                    "seconds": sum(cue["seconds"] for cue in body["effects"]),
                    "effects": [{"seed": 42, **cue} for cue in body["effects"]],
                }
            )
        return fail(404)

    @asynccontextmanager
    async def serve(self):
        app = web.Application()
        app.router.add_post("/{path:.*}", self.handle)
        runner = web.AppRunner(app, access_log=None)
        await runner.setup()
        try:
            site = web.TCPSite(runner, LOOPBACK, 0, ssl_context=self.context)
            await site.start()
            self.address = f"{LOOPBACK}:{runner.addresses[0][1]}"
            self.alternate = f"127.0.0.2:{runner.addresses[0][1]}"
            await web.TCPSite(
                runner, "127.0.0.2", runner.addresses[0][1], ssl_context=self.context
            ).start()
            yield self
        finally:
            await runner.cleanup()


@asynccontextmanager
async def home(config, component=None):
    media = config / "media"
    media.mkdir(parents=True, exist_ok=True)
    if component is not None:
        shutil.copytree(
            component,
            config / "custom_components" / DOMAIN,
            ignore=shutil.ignore_patterns("__pycache__"),
            dirs_exist_ok=True,
        )
    sys.path.insert(0, str(config))
    hass = HomeAssistant(str(config))
    hass.config.skip_pip = True
    loader.async_setup(hass)
    try:
        # Real base registries, config flow manager and Core services; don't start
        # default_config, frontend, integrations discovery or any HA HTTP server.
        hass.config_entries = config_entries.ConfigEntries(hass, {})
        await loader.async_get_custom_components(hass)
        assert await bootstrap.async_load_base_functionality(hass)
        assert await async_setup_component(hass, "homeassistant", {})
        assert await async_setup_component(hass, "network", {})
        # Core normally boots once per process. Keep its process-wide singleton
        # guard from redirecting the second boot to the first, closed resolver.
        with patch("homeassistant.components.zeroconf.install_multiple_zeroconf_catcher"):
            async_get_async_zeroconf(hass)
        assert await async_setup_component(hass, "persistent_notification", {})
        await async_process_ha_core_config(
            hass, {"media_dirs": {"local": str(config / "media")}}
        )
        for entry in hass.config_entries.async_entries(DOMAIN):
            assert await hass.config_entries.async_setup(entry.entry_id)
        await hass.async_start()
        await hass.async_block_till_done()
        yield hass
    finally:
        await hass.async_stop(force=True)
        sys.path.remove(str(config))


async def self_check(config, stub):
    """Validate the real Core lifecycle and TLS fixture without the component."""
    for _ in range(2):
        async with home(config) as hass:
            assert hass.is_running and hass.services.has_service(
                "homeassistant", "update_entity"
            )
            assert not hass.config_entries.async_entries()
            assert "http" not in hass.config.components
    invitation = stub.invitation()
    auth = f"Bearer {invitation['id']}.{invitation['token']}"

    async with aiohttp.ClientSession(trust_env=False) as client:

        def post(path, pin, body=None):
            return client.post(
                f"https://{stub.address}{path}",
                headers={"Authorization": auth},
                json={} if body is None else body,
                ssl=aiohttp.Fingerprint(sha256(pin).digest()),
                allow_redirects=False,
            )

        try:
            async with post("/v1/pair", stub.other_der):
                raise AssertionError("unexpected success with mismatched TLS pin")
        except aiohttp.ServerFingerprintMismatch:
            pass
        assert not stub.calls, "a request reached the fixture with the wrong pin"
        async with post("/v1/pair", stub.der) as response:
            assert response.status == 200
            paired = await response.json()
        assert paired["role"] == "lights" and paired["token"] != invitation["token"]
        async with post("/v1/lights", stub.der) as response:
            assert response.status == 401, "invitation token was usable after pairing"
        auth = f"Bearer {invitation['id']}.{paired['token']}"
        async with post("/v1/lights", stub.der) as response:
            assert response.status == 200
            snapshot = await response.json()
        assert len(snapshot["lights"]) == 2 and snapshot["server_id"] == SERVER_ID
        body = {"device_id": UID, "instance": "stale", "mode": "rt"}
        async with post(LIGHT, stub.der, body) as response:
            assert response.status == 409
        assert stub.targets[UID]["mode"] == "off"
        async with post(LIGHT, stub.der, {**body, "instance": "curtain-1"}) as response:
            assert response.status == 200
        assert stub.targets[UID]["mode"] == "rt"
        stub.targets[UID].update(state="playing", session="s", playable_effects=["wave"])
        body = {
            "instance": "curtain-1",
            "session": "s",
            "effects": [{"effect": "wave", "seconds": 1, "seed": 0}],
        }
        async with post(PLAY, stub.der, body) as response:
            assert (
                response.status == 200 and (await response.json())["effects"][0]["seed"] == 0
            )
    print(
        "PASS harness self-check: real HA Core boot/stop twice; TLS pin, pairing, snapshot, conflict, light and cue fixture",
        flush=True,
    )


async def flow(hass, invitation, flow_id=None):
    if flow_id is None:
        form = await hass.config_entries.flow.async_init(
            DOMAIN, context={"source": config_entries.SOURCE_USER}
        )
        if form["type"] == data_entry_flow.FlowResultType.ABORT:
            return form
        assert form["type"] == data_entry_flow.FlowResultType.FORM
        assert {getattr(field, "schema", field) for field in form["data_schema"].schema} == {
            "invitation"
        }
        flow_id = form["flow_id"]
    result = await hass.config_entries.flow.async_configure(
        flow_id, {"invitation": json.dumps(invitation)}
    )
    await hass.async_block_till_done()
    return result


def checked_entry(hass, entry_id=None):
    entries = hass.config_entries.async_entries(DOMAIN)
    assert len(entries) == 1, "expected one config entry for the server"
    entry = entries[0]
    assert entry_id is None or entry.entry_id == entry_id
    assert entry.state is config_entries.ConfigEntryState.LOADED, entry.state
    return entry


def entities(hass, entry, domain=None):
    return [
        item
        for item in er.async_entries_for_config_entry(er.async_get(hass), entry.entry_id)
        if domain is None or item.domain == domain
    ]


def state(hass, item):
    return hass.states.get(item.entity_id)


def device_entity(hass, entry, item, domain):
    assert item.device_id, "no HA device is associated with the light"
    matches = [
        peer for peer in entities(hass, entry, domain) if peer.device_id == item.device_id
    ]
    assert len(matches) == 1, (item.entity_id, domain, matches)
    return matches[0]


async def call(hass, item, service, *, domain=None, response=False, **data):
    return await hass.services.async_call(
        domain or item.domain,
        service,
        {"entity_id": item.entity_id, **data},
        blocking=True,
        return_response=response,
    )


async def rejected(awaitable):
    try:
        await awaitable
    except (HomeAssistantError, vol.Invalid):
        return
    raise AssertionError("HA accepted a command that should have been rejected")


async def refresh(hass, item):
    # Use the actual Core coordinator directly to avoid polling and request debouncing.
    entity = hass.data[DATA_INSTANCES][item.domain].get_entity(item.entity_id)
    assert entity is not None, item.entity_id
    await entity.coordinator.async_refresh()
    await hass.async_block_till_done()


def assert_identities(hass, entry, items):
    actual = {
        (item.entity_id, item.unique_id, item.device_id) for item in entities(hass, entry)
    }
    assert all((item.entity_id, item.unique_id, item.device_id) in actual for item in items)


async def controls(hass, stub, main, preference, peer, peer_preference):
    assert not stub.writes(), "pair or first refresh sent a write"
    assert "rt" in state(hass, preference).attributes["options"]
    assert "rt" not in state(hass, peer_preference).attributes["options"]
    await rejected(call(hass, main, "turn_on"))
    assert not stub.writes(), "power-on guessed an unset preference"
    await call(hass, preference, "select_option", option="effect")
    assert not stub.writes() and state(hass, main).state == "off"
    wire = {"device_id": UID, "instance": "curtain-1"}

    async def command(service, expected, **kwargs):
        before = len(stub.calls)
        await call(hass, main, service, **kwargs)
        calls = stub.calls[before:]
        writes = [(path, data) for path, data in calls if path.startswith("/v1/targets/")]
        assert writes == [(LIGHT, {**wire, **expected})], writes
        assert calls[-1] == ("/v1/lights", {}), "command did not refresh the snapshot"

    await command("turn_on", {"mode": "effect", "expected_on": False})
    assert state(hass, main).state == "on" and stub.targets[UID]["state"] == "idle"
    await command("turn_on", {"brightness": 100, "expected_on": True}, brightness=255)
    stub.targets[UID]["mode"] = "off"  # Changed by hand since the last poll.
    await command(
        "turn_on", {"mode": "effect", "brightness": 100, "expected_on": False}, brightness=255
    )
    assert (
        state(hass, main).attributes["brightness"] == 255
        and stub.targets[UID]["mode"] == "effect"
    )
    await command(
        "turn_on", {"mode": "color", "rgbw": [11, 22, 33, 44]}, rgbw_color=[11, 22, 33, 44]
    )
    assert stub.targets[UID]["rgbw"] == [11, 22, 33, 44]
    await command("turn_on", {"mode": "rt"}, effect="rt")
    assert stub.targets[UID]["mode"] == "rt"
    await command("turn_off", {"mode": "off"})
    assert state(hass, main).state == "off" and state(hass, peer).state == "on"
    print(
        "PASS light controls, explicit power-on preference, brightness/color/RT and refresh",
        flush=True,
    )


async def effects(hass, stub, main, sensor):
    cues = [{"effect": "wave", "seconds": 2}, {"effect": "wave", "seconds": 1, "seed": 0}]
    assert hass.services.has_service(DOMAIN, "play_effects")
    before = len(stub.writes())
    await rejected(
        call(hass, main, "play_effects", domain=DOMAIN, response=True, effects=cues)
    )
    assert len(stub.writes()) == before, "played a cue when off or idle"
    stub.targets[UID].update(
        mode="rt", state="playing", session="session-1", frames=7, playable_effects=["wave"]
    )
    await refresh(hass, main)
    assert state(hass, sensor).state == "playing"
    for invalid in (
        [],
        cues * 9,
        [{"effect": "wave", "seconds": 61}] * 2,
        [{"effect": "not-approved", "seconds": 1}],
    ):
        await rejected(
            call(hass, main, "play_effects", domain=DOMAIN, response=True, effects=invalid)
        )
    assert len(stub.writes()) == before, "sent a locally identifiable invalid cue list"
    result = await call(
        hass, main, "play_effects", domain=DOMAIN, response=True, effects=cues
    )
    assert stub.writes()[before:] == [
        (PLAY, {"instance": "curtain-1", "session": "session-1", "effects": cues})
    ]
    # HA entity services may return a mapping keyed by entity ID.
    result = result.get(main.entity_id, result)
    assert result["session"] == "session-1" and result["seconds"] == 3
    assert [cue["seed"] for cue in result["effects"]] == [42, 0]
    stub.targets[UID]["effects_busy"] = True
    await refresh(hass, main)
    await rejected(call(hass, main, "play_effects", domain=DOMAIN, effects=cues))
    assert len(stub.writes()) == before + 1, "sent playback while effects were busy"
    stub.targets[UID].update(
        mode="off", state="idle", session=None, effects_busy=False, playable_effects=[]
    )
    await refresh(hass, main)
    print(
        "PASS ordered cue service, response, zero seed, and no writes on invalid/idle/busy",
        flush=True,
    )


async def identities_and_availability(hass, stub, entry, main, peer):
    before = len(stub.writes())
    for available, observed in [(False, None), (True, None), (True, time.time() - 60)]:
        stub.targets[UID].update(available=available, observed_at=observed)
        await refresh(hass, peer)
        assert state(hass, main).state == "unavailable"
        assert state(hass, peer).state == "on"
        assert len(stub.writes()) == before
    stub.targets[UID].update(
        available=True, observed_at=int(time.time()), id="renamed", instance="curtain-2"
    )
    await refresh(hass, peer)
    assert len(entities(hass, entry, "light")) == 2 and state(hass, main).state == "off"
    assert_identities(hass, entry, [main, peer])
    assert len(stub.writes()) == before
    await call(hass, main, "turn_on", effect="effect")
    renamed = "/v1/targets/renamed/light"
    assert stub.writes()[before:] == [
        (renamed, {"device_id": UID, "instance": "curtain-2", "mode": "effect"})
    ]

    # Replace the physical UID without warning HA, under the same routing name.
    del stub.targets[UID]
    stub.targets[REPLACEMENT] = light(REPLACEMENT, "renamed", "curtain-3")
    await rejected(call(hass, main, "turn_on", effect="effect"))
    assert stub.writes()[before + 1 :] == [
        (renamed, {"device_id": UID, "instance": "curtain-2", "mode": "effect"})
    ]
    await refresh(hass, peer)
    assert state(hass, main) is None or state(hass, main).state == "unavailable"
    assert stub.targets[REPLACEMENT]["mode"] == "off"
    # A rejected write (including a transient 503) must never be replayed automatically.
    stub.fail_next_write = 503
    await rejected(call(hass, peer, "turn_off"))
    assert stub.writes()[before + 2 :] == [
        (
            "/v1/targets/peer/light",
            {
                "device_id": PEER,
                "instance": "peer-1",
                "mode": "off",
            },
        )
    ]
    assert stub.targets[PEER]["mode"] == "effect"
    stub.snap_status = 503
    await refresh(hass, peer)
    assert state(hass, peer).state == "unavailable"
    stub.snap_status = 200
    await refresh(hass, peer)
    assert state(hass, peer).state == "on" and len(stub.writes()) == before + 3

    assert await hass.config_entries.async_reload(entry.entry_id)
    await hass.async_block_till_done()
    (replacement,) = (
        item
        for item in entities(hass, entry, "light")
        if item.entity_id not in {main.entity_id, peer.entity_id}
        and (item_state := state(hass, item)) is not None
        and item_state.state == "off"
    )
    assert replacement.unique_id != main.unique_id
    assert replacement.device_id not in {main.device_id, peer.device_id, None}
    assert_identities(hass, entry, [peer])
    assert len(stub.writes()) == before + 3, "replacement setup issued a write"
    print(
        "PASS per-device/whole-snapshot availability, rename, stale replacement, and no write retries",
        flush=True,
    )


async def reauthenticate(hass, stub, entry, peer):
    stub.tokens.clear()
    await refresh(hass, peer)
    flows = hass.config_entries.flow.async_progress_by_handler(
        DOMAIN, include_uninitialized=True
    )
    pending = [
        item for item in flows if item["context"]["source"] == config_entries.SOURCE_REAUTH
    ]
    assert len(pending) == 1 and pending[0]["context"]["entry_id"] == entry.entry_id
    before = len(stub.writes())
    result = await flow(hass, stub.invitation(), pending[0]["flow_id"])
    assert result["type"] == data_entry_flow.FlowResultType.ABORT
    checked_entry(hass, entry.entry_id)
    assert state(hass, peer).state == "on" and len(stub.writes()) == before
    print("PASS automatic reauth on revoked token; same entry, no writes", flush=True)


async def integration(config, component, stub):
    async with home(config, component) as hass:
        result = await flow(hass, stub.invitation(bad_pin=True))
        assert result["type"] == data_entry_flow.FlowResultType.FORM and result["errors"]
        assert not stub.calls and not hass.config_entries.async_entries(DOMAIN)
        invitation = stub.invitation()
        stub.snap_status = 503
        result = await flow(hass, invitation, result["flow_id"])
        assert result["type"] == data_entry_flow.FlowResultType.FORM and result["errors"]
        stub.snap_status = 200
        result = await flow(hass, invitation, result["flow_id"])
        assert stub.calls.count(("/v1/pair", {})) == 1
        assert result["type"] == data_entry_flow.FlowResultType.CREATE_ENTRY, result["type"]
        entry = checked_entry(hass)
        entry_id = entry.entry_id
        lights = entities(hass, entry, "light")
        assert len(lights) == 2
        (main,) = (item for item in lights if state(hass, item).state == "off")
        (peer,) = (item for item in lights if state(hass, item).state == "on")
        assert main.device_id != peer.device_id
        preference = device_entity(hass, entry, main, "select")
        sensor = device_entity(hass, entry, main, "sensor")
        peer_preference = device_entity(hass, entry, peer, "select")
        assert state(hass, sensor).state == "idle"
        duplicate = await flow(hass, stub.invitation())
        assert duplicate["type"] == data_entry_flow.FlowResultType.ABORT
        checked_entry(hass, entry_id)
        print(
            "PASS pinned config flow, entity/device registration and duplicate entry prevention",
            flush=True,
        )
        await controls(hass, stub, main, preference, peer, peer_preference)
        writes = deepcopy(stub.writes())
        pair_count = stub.calls.count(("/v1/pair", {}))
        assert await hass.config_entries.async_unload(entry_id)
        assert not hass.services.has_service(DOMAIN, "play_effects"), (
            "last unloaded entry leaked its service"
        )
        assert state(hass, main) is None or state(hass, main).state == "unavailable"
        assert await hass.config_entries.async_setup(entry_id)
        await hass.async_block_till_done()
        checked_entry(hass, entry_id)
        assert state(hass, preference).state == "effect" and state(hass, main).state == "off"
        assert stub.writes() == writes and stub.calls.count(("/v1/pair", {})) == pair_count

    async with home(config) as hass:
        entry = checked_entry(hass, entry_id)
        assert_identities(hass, entry, [main, peer, sensor, preference])
        assert state(hass, preference).state == "effect" and state(hass, main).state == "off"
        assert stub.writes() == writes and stub.calls.count(("/v1/pair", {})) == pair_count
        print(
            "PASS unload/load and fresh Core restart preserve registry and preference without pairing or writes",
            flush=True,
        )
        form = await hass.config_entries.flow.async_init(
            DOMAIN,
            context={"source": config_entries.SOURCE_RECONFIGURE, "entry_id": entry_id},
        )
        stub.address = stub.alternate
        result = await flow(hass, stub.invitation(), form["flow_id"])
        assert result["reason"] == "reconfigure_successful"
        entry = checked_entry(hass, entry_id)
        assert entry.data["endpoint"]["listen"] == stub.alternate
        assert stub.alternate in entry.title
        assert_identities(hass, entry, [main, peer, sensor, preference])
        assert stub.writes() == writes and state(hass, preference).state == "effect"
        print("PASS new server IP, same entities and preference, no control writes")
        await effects(hass, stub, main, sensor)
        await identities_and_availability(hass, stub, entry, main, peer)
        await reauthenticate(hass, stub, entry, peer)


async def endpoint(config, component, invitation_path, expected_lights):
    invitation = json.loads(invitation_path.read_text())
    endpoint = invitation["endpoint"]
    host, sep, port = endpoint["listen"].rpartition(":")
    if (
        host != LOOPBACK
        or not sep
        or not port.isdecimal()
        or not (1 <= int(port) <= 65535)
        or not endpoint["certificate"]
    ):
        raise SystemExit("Use a disposable TLS invitation advertising 127.0.0.1:PORT")
    async with home(config, component) as hass:
        result = await flow(hass, invitation)
        assert result["type"] == data_entry_flow.FlowResultType.CREATE_ENTRY, (
            result["type"],
            result.get("errors"),
        )
        entry = checked_entry(hass)
        entry_id = entry.entry_id
        lights = entities(hass, entry, "light")
        assert len(lights) == expected_lights, (
            f"expected {expected_lights} lights; got {len(lights)}"
        )
        assert hass.services.has_service(DOMAIN, "play_effects")
        for item in lights:
            assert state(hass, item) is not None
            device_entity(hass, entry, item, "sensor")
        assert await hass.config_entries.async_reload(entry_id)
        await hass.async_block_till_done()
        assert_identities(hass, checked_entry(hass, entry_id), lights)
    async with home(config) as hass:
        assert_identities(hass, checked_entry(hass, entry_id), lights)
    print(
        f"PASS endpoint mode: real pairing, {expected_lights} lights, reload and restart; no control services invoked",
        flush=True,
    )


async def run(args):
    with tempfile.TemporaryDirectory(prefix="meowlights-ha-") as temporary:
        root = Path(temporary)
        if args.invitation:
            await endpoint(
                root / "config", args.component, args.invitation, args.expect_lights
            )
            return
        async with Stub(root).serve() as stub:
            if args.self_check:
                await self_check(root / "config", stub)
            else:
                await integration(root / "config", args.component, stub)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--component", type=Path, default=COMPONENT)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument(
        "--self-check",
        action="store_true",
        help="verify HA Core and HTTPS fixture without MeowLights",
    )
    modes.add_argument(
        "--invitation",
        type=Path,
        help="consume a fresh invitation for a disposable Rust endpoint",
    )
    parser.add_argument(
        "--expect-lights", type=int, default=0, help="exact light count in --invitation mode"
    )
    args = parser.parse_args()
    if {name for _, name in socket.if_nameindex()} != {"lo"}:
        parser.error("requires a loopback-only netns: unshare -Urn, then ip link set lo up")
    if args.expect_lights < 0 or (args.expect_lights and not args.invitation):
        parser.error("--expect-lights requires --invitation and a nonnegative count")
    if not args.self_check and not (args.component / "manifest.json").is_file():
        parser.error(
            f"component not found at {args.component}; run --self-check to test the harness alone"
        )
    logging.basicConfig(level=logging.WARNING, format="%(levelname)s %(name)s: %(message)s")
    asyncio.run(run(args))


if __name__ == "__main__":
    main()
