"""Stock Twinkly client against MeowLights and a loopback-only RGBW controller."""

import asyncio
import base64
import json
import socket
import time
from itertools import pairwise

from aiohttp import ClientSession
from config import sandbox
from discovery import broadcast
from follow import LOOPBACK, WatchController, WatchServer, controller, wait_for
from player import count
from ttls.client import Twinkly


class Frames(list):
    """Timestamp complete UDP frames at the receiver, outside the playback clock."""

    def __init__(self):
        super().__init__()
        self.times = []

    def append(self, frame):
        self.times.append(time.monotonic())
        super().append(frame)

    def max_gap(self, start):
        return max(b - a for a, b in pairwise(self.times[start:])) * 1000


class Lamp(WatchController):
    def handle_request(self):
        s = self.server
        path = self.path.removeprefix("/xled/v1/")
        if path == "led/rt/frame" and s.first is None:
            # A real RGBW controller can take over 750 ms to start RT.
            time.sleep(1.6)
        if path == "led/color" and self.command == "GET":
            s.read_started = True
            time.sleep(1.1)
        if path == "gestalt":
            return self.reply(
                uuid=s.uid,
                mac="02:00:00:00:00:01",
                device_name="Test",
                product_code="TEST",
                bytes_per_led=4,
                led_profile="RGBW",
                number_of_led=len(s.layout["coordinates"]),
                private_field="hidden",
            )
        if path in ("led/out/brightness", "led/color", "movies", "movies/current"):
            if self.headers.get("X-Auth-Token") != s.header:
                return self.reply(401)
            if self.command == "POST":
                data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                s.writes.append(path)
                if path == "led/out/brightness" and data["value"] == 42:
                    time.sleep(1)  # Already executing when the admission deadline passes.
                s.values[path] = data
                if s.reject:
                    s.reject = False
                    return self.reply(401)
                return self.reply()
            return self.reply(**s.values[path])
        return super().handle_request()

    do_GET = do_POST = handle_request


def free_port():
    with socket.socket() as sock:
        sock.bind((LOOPBACK, 0))
        return sock.getsockname()[1]


def reachable(port):
    with socket.socket() as sock:
        sock.settimeout(0.2)
        return sock.connect_ex((LOOPBACK, port)) == 0


async def run(cli, path, s):
    port = free_port()
    original = (
        path.read_text()
        .replace("fps: 16", "fps: 30")
        .replace("follow_playlist: false", "follow_rt: true")
    )

    def write(addr, source=original, extra=""):
        listener = f'    xled: {{listen: "{LOOPBACK}:{addr}"}}\n' if addr else ""
        temp = path.with_suffix(".tmp")
        temp.write_text(source + listener + extra)
        temp.replace(path)

    write(port)
    opts = ("--config", path)
    cli.admin("init", *opts)
    with broadcast(s.pin) as fixture:
        cli.run("device", "add", "fixture", "--id", "saved", "--state", cli.state, *fixture)
    first = s.sessions

    def status():
        return cli.remote("status")

    def active():
        return status()["targets"][0]

    with cli.server(*opts):
        wait_for("first login", lambda: s.sessions > first)
        async with ClientSession() as session:

            def client(p):
                return Twinkly(f"{LOOPBACK}:{p}", session, timeout=5)

            a, b = client(port), client(port)

            async def raw(p, key, expected, token="", body=None):
                async with session.request(
                    "GET" if body is None else "POST",
                    f"http://{LOOPBACK}:{p}/xled/v1/{key}",
                    json=body,
                    headers={"X-Auth-Token": token},
                ) as response:
                    assert response.status == expected, (key, response.status, expected)
                    if expected == 200:
                        return await response.json()

            assert "private_field" not in await a.get_details()
            assert (await a.get_firmware_version())["version"] == "test"
            await raw(port, "led/mode", 401)
            login = await raw(
                port, "login", 200, body={"challenge": base64.b64encode(bytes(32)).decode()}
            )
            pending = login["authentication_token"]
            await raw(port, "led/mode", 401, pending)
            await raw(port, "verify", 200, pending, {})
            await raw(port, "led/mode", 200, pending)
            await raw(port, "logout", 200, pending, {})
            await raw(port, "led/mode", 401, pending)
            token = await a.ensure_token()
            await raw(port, "reset", 404, token, {})
            await raw(port, "led/mode", 400, token, {"mode": "invalid"})
            await raw(port, "led/out/brightness", 400, token, {"value": 300, "type": "A"})
            # Occupy the owner and all 15 remaining HTTP permits. Expired
            # writes must free queue capacity before the slow read returns.
            slow = asyncio.create_task(raw(port, "led/color", 200, token))
            async with asyncio.timeout(3):
                while not getattr(s, "read_started", False):
                    await asyncio.sleep(0.01)
            before = len(s.writes)
            await asyncio.gather(
                *(
                    raw(port, "led/out/brightness", 503, token, {"value": 35, "type": "A"})
                    for _ in range(15)
                )
            )
            assert not slow.done()
            await asyncio.gather(slow, *(raw(port, "led/mode", 200, token) for _ in range(2)))
            assert len(s.writes) == before
            await a.set_mode("movie")
            await a.set_mode("rt")
            # HA immediately refreshes the coordinator, starting with gestalt.
            assert (await a.get_details())["device_name"] == "Test"
            assert (await a.get_mode())["mode"] == "rt"
            wait_for("frames", lambda: len(s.frames) > 4)
            show = active()["session"]
            instance = active()["instance"]

            async def poll(c):
                await c.get_details()
                assert (await c.get_brightness())["value"] == 70
                assert await c.is_on()
                assert (await c.get_mode())["mode"] == "rt"
                assert (await c.get_saved_movies())["movies"][0]["id"] == 1
                assert (await c.get_current_movie())["id"] == 1

            start = len(s.frames)
            wait_for("baseline", lambda: len(s.frames) >= start + 30)
            baseline = s.frames.max_gap(start)
            start = len(s.frames)
            await a.set_brightness(70)
            for _ in range(10):
                await asyncio.gather(poll(a), poll(b))
                await b.logout()
                await asyncio.sleep(0.1)
            await raw(port, "logout", 200, token, {})
            await poll(a)
            assert token != await a.ensure_token()
            assert len(s.frames) > start + 10, "UDP stopped during polling"
            gap = s.frames.max_gap(start)
            # Scheduler jitter varies across CI machines. Login count and the
            # actual token of every packet below are the deterministic checks.
            print(f"30 fps maximum gap (ms): baseline {baseline:.1f}, polling {gap:.1f}")
            print("PASS ttls polling, renewal and independent virtual sessions")
            other = free_port()
            with socket.socket() as blocker:
                blocker.bind((LOOPBACK, 0))
                blocker.listen()
                occupied = blocker.getsockname()[1]
                extra = f'  spare:\n    uid: unknown\n    xled: {{listen: "{LOOPBACK}:{occupied}"}}\n'
                write(other, extra=extra)
                wait_for("bind error", lambda: status()["config"]["reload_failed"])
                assert not reachable(other)
                await poll(a)
            wait_for("automatic retry", lambda: reachable(other) and not reachable(port))
            await raw(occupied, "gestalt", 503)
            await raw(other, "led/mode", 401, await a.ensure_token())
            await poll(client(other))
            write(None)
            wait_for("bridge removed", lambda: not reachable(other))
            write(port)
            wait_for("bridge restored", lambda: reachable(port))
            c = client(port)
            await raw(port, "gestalt", 200)
            await poll(c)
            assert active()["session"] == show and s.sessions == first + 1
            assert {t for t, _ in s.frames} == {first + 1}
            print("PASS hot reload, failed bind rollback, retry and uninterrupted RT")
            s.rt_faults = [503] * 100
            wait_for("monitor retries", lambda: len(s.rt_faults) <= 96)
            await c.set_brightness(65)
            assert (await c.get_brightness())["value"] == 65
            assert active()["session"] == show
            await c.set_mode("movie")
            wait_for("yield", lambda: active()["state"] == "idle", timeout=3)
            s.rt_faults = []
            assert s.mode == "movie"
            print("PASS brightness and manual mode override during RT monitor retries")
            await c.set_current_movie(1)
            await c.set_static_colour((4, 1, 2, 3))
            assert s.mode == "color" and s.values["led/color"]["white"] == 4
            await c.turn_off()
            assert not await c.is_on()
            write(port, original.replace("playlist: winter", "playlist: summer"))
            wait_for(
                "new revision",
                lambda: status()["config"]["pending"] == []
                and active()["instance"] != instance,
            )
            await c.get_mode()
            assert s.sessions == first + 1
            old = await c.ensure_token()
            write(port, original.replace("uid: fixture", "uid: missing"))
            wait_for(
                "unregistered", lambda: status()["config"]["needs_enrollment"] == ["fir"]
            )
            await raw(port, "led/mode", 401, old, {"mode": "rt"})
            await raw(port, "gestalt", 503)
            write(port, original.replace("follow_rt: true", "follow_rt: false"))
            wait_for("manual", lambda: status()["targets"])
            m = client(port)
            before = len(s.writes)
            await m.set_brightness(42)
            assert len(s.writes) == before + 1
            await m.set_brightness(70)
            await m.set_mode("playlist")
            count = s.sessions
            state = active()
            cli.remote(
                "--target",
                "fir",
                "play",
                state["approved"][0]["revision"],
                "--instance",
                state["instance"],
            )
            wait_for("manual playback", lambda: active()["state"] == "playing")
            await poll(m)
            assert s.sessions == count
            cli.remote("--target", "fir", "stop", active()["session"])
            assert (await m.get_mode())["mode"] == "playlist"
            assert s.sessions == count
            manual = original.replace("follow_rt: true", "follow_rt: false")
            original_token = await m.ensure_token()
            write(port, manual.replace("fir:", "renamed:"))
            wait_for("rename", lambda: active()["id"] == "renamed")
            await raw(port, "led/mode", 200, original_token)
            write(port, original.replace("fir:", "renamed:"))
            wait_for("manual to follower", lambda: active()["following"])
            await raw(port, "led/mode", 200, original_token)
            write(port, manual.replace("fir:", "renamed:"))
            wait_for("back to manual", lambda: not active()["following"])
            await raw(port, "led/mode", 200, original_token)
            assert s.sessions == count
            s.header = "expired"
            await raw(port, "led/mode", 200, original_token)
            count += 1
            assert s.sessions == count
            s.reject = True
            before = len(s.writes)
            await raw(
                port,
                "led/out/brightness",
                502,
                await m.ensure_token(),
                {"type": "A", "value": 35},
            )
            assert len(s.writes) == before + 1
            await m.get_mode()
            assert s.sessions == count + 1
            print("PASS overrides, UID revocation, manual playback, no POST replay")


class EmptyLamp(Lamp):
    def do_GET(self):
        s = self.server
        assert isinstance(s, WatchServer)
        path = self.path.removeprefix("/xled/v1/")
        if s.case == "linear" and path in ("playlist", "playlist/current"):
            s.playlist_reads.append(path)
            return self.reply(404)
        if s.case == "unmapped" and path == "led/layout/full":
            s.maps += 1
            return self.reply(404)
        return super().do_GET()


async def empty_bridge(surface):
    with sandbox() as (cli, path), controller(cli.root, surface) as (s, pin):
        s.RequestHandlerClass = EmptyLamp
        s.mode = "off"
        s.reject = False
        s.values = {
            "led/out/brightness": {"mode": "enabled", "value": 100},
            "movies": {"movies": []},
        }
        if surface == "linear":
            s.layout = {
                "source": "linear",
                "synthesized": True,
                "coordinates": [
                    {"x": i / (count - 1), "y": i / (count - 1)} for i in range(count)
                ],
            }
        port = free_port()
        bridge = (
            path.read_text().split("    playlist:")[0]
            + f'    xled: {{listen: "{LOOPBACK}:{port}"}}\n'
        )
        if surface == "unmapped":
            bridge += "    playlist: winter\n    follow_rt: true\n"
        path.write_text(bridge)
        opts = ("--config", path)
        cli.admin("init", *opts)
        with broadcast(pin) as fixture:
            cli.run(
                "device", "add", "fixture", "--id", "saved", "--state", cli.state, *fixture
            )
        assert s.maps >= 2 and not s.playlist_reads

        def status():
            return cli.remote("--target", "fir", "status")

        with cli.server(*opts):
            initial = status()
            assert initial["target"]["surface"] == surface, initial
            assert not initial["approved"] and not initial["following"]
            blocked = ["fir"] if surface == "unmapped" else []
            assert cli.remote("status")["config"]["playback_blocked"] == blocked
            async with ClientSession() as session:
                lamp = Twinkly(f"{LOOPBACK}:{port}", session, timeout=5)
                assert (await lamp.get_details())["device_name"] == "Test"
                assert (await lamp.get_mode())["mode"] == "off"
                assert (await lamp.get_saved_movies())["movies"] == []
                assert (await lamp.get_brightness())["value"] == 100
                if surface == "linear":
                    await lamp.set_brightness(65)
                    assert (await lamp.get_brightness())["value"] == 65
                    assert not s.frames and s.writes == ["led/out/brightness"]
                    temp = path.with_suffix(".tmp")
                    temp.write_text(bridge + "    playlist: winter\n    follow_rt: true\n")
                    temp.replace(path)
                    wait_for("winter follower", lambda: status().get("follow_rt"))
                    await lamp.set_mode("rt")
                    wait_for("linear RT frames", lambda: len(s.frames) >= 4)
                    assert status()["state"] == "playing"
                    await lamp.turn_off()
                    wait_for("manual override", lambda: status()["state"] == "idle")
                    assert s.mode == "off" and not await lamp.is_on()
                else:
                    assert not s.writes and not s.frames
                    path.write_text(bridge.split("    playlist:")[0])
                    wait_for(
                        "unassigned bridge",
                        lambda: not cli.remote("status")["config"]["playback_blocked"],
                    )
                    assert (await lamp.get_mode())["mode"] == "off"
        assert not s.playlist_reads, s.playlist_reads
        print(f"PASS {surface} bridge without onboard playlist or movies")


if __name__ == "__main__":
    asyncio.run(empty_bridge("linear"))
    asyncio.run(empty_bridge("unmapped"))
    with sandbox() as (cli, path), controller(cli.root, "bridge") as (s, pin):
        s.RequestHandlerClass = Lamp
        s.frames = Frames()
        s.pin = pin
        s.reject = False
        s.values = {
            "led/out/brightness": {"mode": "enabled", "value": 100},
            "led/color": {"red": 0},
            "movies": {"movies": [{"id": 1, "name": "test"}]},
            "movies/current": {"id": 1},
        }
        asyncio.run(run(cli, path, s))
