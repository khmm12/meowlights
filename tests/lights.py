"""Private TLS lighting API; no XLED listener, home credentials or LAN broadcast."""

import base64
import http.client
import json
import ssl
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager

from config import sandbox
from follow import LOOPBACK, WatchController, controller, wait_for


class Light(WatchController):
    def handle_request(self):
        s = self.server
        path = self.path.removeprefix("/xled/v1/")
        if path == "led/layout/full" and s.case == "unmapped":
            s.maps += 1
            return self.reply(404)
        if path == "led/mode" and self.command == "GET" and s.offline:
            return self.reply(503)
        if path not in s.values:
            return super().handle_request()
        if self.headers.get("X-Auth-Token") != s.header:
            return self.reply(401)
        if self.command == "GET":
            return self.reply(**s.values[path])
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        s.writes.append(path)
        s.values[path] = data
        if s.reject:
            s.reject = False
            return self.reply(401)
        return self.reply()

    do_GET = do_POST = handle_request


def post(p, action, body=None, expect=200):
    host, port = p["endpoint"]["listen"].split(":")
    assert host == LOOPBACK
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_verify_locations(cadata=base64.b64decode(p["endpoint"]["certificate"]))
    with closing(http.client.HTTPSConnection(host, int(port), context=ctx, timeout=16)) as c:
        auth = f"Bearer {p['id']}.{p['token']}"
        c.request("POST", f"/v1/{action}", json.dumps(body or {}), {"Authorization": auth})
        response = c.getresponse()
        assert response.status == expect, (action, response.status, expect)
        if expect == 200:
            result = json.loads(response.read())
            assert result["ok"]
            return result


def invite(cli, *uids):
    out = cli.root / "lights.invite"
    args = [value for uid in uids for value in ("--uid", uid)]
    cli.admin("invite", "--role", "lights", *args, "-o", out)
    p = json.loads(out.read_bytes())
    out.unlink()
    return p


def pair(cli, *uids):
    p = invite(cli, *uids)
    grant = post(p, "pair")
    assert grant["role"] == "lights"
    return dict(p, token=grant["token"])


@contextmanager
def installation():
    with sandbox() as (cli, path):
        path.write_text(
            path.read_text().replace("follow_playlist: false", "follow_rt: true")
            + "  strip:\n    uid: strip\n"
        )
        args = ("--config", path, "--read-only")
        cli.admin("init", "--config", path, "--tls")
        with controller(cli.root, "success") as (fir, a):

            def enroll(lamp, pin):
                lamp.RequestHandlerClass = Light
                lamp.mode = "off"
                lamp.values = {
                    "led/out/brightness": {"type": "A", "value": 71},
                    "led/color": {"red": 3, "green": 4, "blue": 5, "white": 6},
                }
                lamp.offline = lamp.reject = False
                # Pin both loopback endpoints without running LAN discovery.
                saved = json.loads(pin.read_bytes())
                saved["playlist"] = None
                devices[lamp.uid] = dict(
                    name=lamp.uid,
                    pin=saved,
                    layout=None if lamp.case == "unmapped" else lamp.layout,
                )

            devices = {}
            enroll(fir, a)
            with controller(cli.root, "unmapped", uid="strip", host="127.0.0.2") as (
                strip,
                b,
            ):
                enroll(strip, b)
                (cli.state / "devices.json").write_text(
                    json.dumps(dict(version=1, devices=devices))
                )
                yield cli, args, fir, strip


def main():
    with installation() as (cli, args, fir, strip):
        with cli.server(*args):
            assert not cli.remote("status")["config"]["pending"]
            reader = pair(cli, "fixture")
            scoped = pair(cli, "fixture", "strip")
            for action in (
                "status",
                "list",
                "geometry",
                "pull",
                "push",
                "config",
                "devices",
                "play",
                "stop",
                "targets/fir/status",
                "targets/fir/play",
                "targets/fir/stop",
                "targets/fir/geometry",
            ):
                post(reader, action, expect=403)
            post(json.loads(cli.profile.read_bytes()), "lights", expect=403)
            post(
                reader,
                "targets/strip/light",
                {"device_id": "strip", "instance": "stale", "mode": "off"},
                403,
            )
            post(
                reader,
                "targets/strip/play_effects",
                {"instance": "stale", "session": "stale", "effects": []},
                403,
            )
            post(reader, "lights", {"uid": "strip"}, 400)
            snapshot = post(reader, "lights")
            server_id = snapshot["server_id"]
            (first,) = snapshot["lights"]
            assert first["device_id"] == "fixture" and first["can_show"]
            assert not fir.writes and not strip.writes

            def lights():
                return {x["id"]: x for x in post(scoped, "lights")["lights"]}

            both = lights()
            strip_state = both["strip"]
            assert strip_state["surface"] == "unmapped" and not strip_state["can_show"]
            assert strip_state["rgbw"] == [3, 4, 5, 6] and strip_state["brightness"] == 71
            assert all(x["mode"] == "off" and x["available"] for x in both.values())
            sessions = fir.sessions, strip.sessions
            time.sleep(1.2)  # YAML reconciliation must not release an active API owner.
            assert lights()["strip"]["available"] and sessions == (
                fir.sessions,
                strip.sessions,
            )

            def command(x, expect=200, **change):
                params = {"instance": x["instance"], "device_id": x["device_id"]}
                return post(scoped, f"targets/{x['id']}/light", params | change, expect)

            command(first, 409, instance="stale", mode="effect")
            command(first, 409, device_id="strip", mode="effect")
            command(strip_state, 409, mode="rt", brightness=40)
            for invalid in (
                {},
                {"brightness": 0},
                {"brightness": 101},
                {"mode": "color", "rgbw": [0, 0, 0, 256]},
                {"mode": "off", "brightness": 21},
                {"mode": "rt", "rgbw": [0] * 4},
                {"mode": None, "brightness": 30},
                {"mode": "playlist"},
                {"extra": True},
            ):
                command(first, 400, **invalid)
            assert not fir.writes and not strip.writes
            with ThreadPoolExecutor(max_workers=2) as pool:
                show = pool.submit(command, first, mode="rt")
                command(strip_state, mode="color", rgbw=[23, 4, 5, 6], brightness=72)
                show.result()
            live = lights()
            playing = live["fir"]
            assert playing["state"] == "playing" and playing["frames"] > 0 and fir.frames
            assert (
                live["strip"]["rgbw"] == [23, 4, 5, 6]
                and live["strip"]["brightness"] == 72
                and strip.mode == "color"
            )
            command(first, brightness=34)
            assert fir.mode == "rt" and fir.sessions == sessions[0]
            overlay = post(
                reader,
                "targets/fir/play_effects",
                {
                    "instance": first["instance"],
                    "session": playing["session"],
                    "effects": [
                        {"effect": "red", "seconds": 1, "seed": 0},
                        {"effect": "blue", "seconds": 15},
                    ],
                },
            )
            assert overlay["effects"][0]["seed"] == 0 and isinstance(
                overlay["effects"][1]["seed"], int
            )
            # A reduced scope must also cancel an already reserved list.
            grant = cli.state / "grants" / reader["id"]
            original = grant.read_bytes()
            grant.write_text(json.dumps(json.loads(original) | {"uids": ["strip"]}))
            wait_for("cue scope withdrawn", lambda: not lights()["fir"]["effects_busy"])
            grant.write_bytes(original)
            assert lights()["fir"]["session"] == playing["session"]
            strip.offline = True
            partial = lights()
            assert (
                partial["fir"]["available"]
                and not partial["strip"]["available"]
                and partial["strip"]["mode"] is None
            )
            strip.offline = False
            fir.mode = "effect"
            wait_for(
                "manual override",
                lambda: cli.remote("--target", "fir", "status")["state"] == "idle",
            )
            assert lights()["fir"]["mode"] == "effect" and not fir.playlist_reads
            strip.reject = True
            before = len(strip.writes)
            command(strip_state, 502, brightness=66)
            assert len(strip.writes) == before + 1
            cli.admin("revoke", reader["id"])
            post(reader, "lights", expect=401)
            post(
                reader,
                "targets/fir/light",
                {"instance": first["instance"], "device_id": "fixture", "mode": "off"},
                401,
            )
            assert fir.mode == "effect"
            command(first, mode="off")
            assert fir.mode == "off"
            command(first, mode="rt")
            path = args[1]
            original = path.read_text()
            path.write_text(original.replace("  fir:", "  renamed:"))
            wait_for(
                "draining active alias", lambda: cli.remote("status")["config"]["pending"]
            )
            draining = lights()["fir"]
            assert draining["mode"] == "rt" and draining["available"]
            assert not draining["can_show"] and not draining["playable_effects"]
            command(first, 409, mode="rt")
            command(first, 409, mode="effect")
            command(first, mode="off")
            wait_for("renamed after off", lambda: "renamed" in lights())
            assert fir.mode == "off" and fir.sessions == sessions[0]
            path.write_text(original)
            wait_for("original name restored", lambda: "fir" in lights())
            print("PASS draining active rename still allows reads and explicit OFF")
            before = len(fir.writes)
            current = lights()["fir"]
            command(current, 409, brightness=70, expected_on=True)
            fir.mode = "color"
            command(current, 409, mode="rt", expected_on=False)
            assert len(fir.writes) == before
            fir.mode = "off"
            print(
                "PASS scoped TLS, shared owner, concurrent RGBW/RT, cue list, manual override, isolated outage, no write replay, revocation"
            )
        with cli.server(*args, pair=False):
            restarted = post(scoped, "lights")
            assert restarted["server_id"] == server_id
            command(first, 409, mode="effect")
            assert fir.mode == "off"
            print("PASS stable server ID, stale instance rejected after restart")


if __name__ == "__main__":
    main()
