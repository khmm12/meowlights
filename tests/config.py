"""YAML authoring, HTTPS and reloads. Run from the kit; only loopback fixtures."""

import base64
import hashlib
import http.client
import json
import os
import socket
import ssl
import sys
import tempfile
import time
from contextlib import closing, contextmanager
from pathlib import Path

from discovery import broadcast
from follow import CLI, LOOPBACK, controller, observe, put, wait_for
from player import layout
from rig import request

FPS = 16
WINTER = """version: 1
name: Winter  # preserve this label
transition: {type: cascade, duration: 1s, feather: 0.25}
scenes:
  - effect: red
    duration: 1s
  - effect: blue
    duration: 1s
    transition: {type: pivot}
  - effect: red
    duration: 1s
    transition: {type: cut}
  - effect: blue  # final scene
    duration: 1s
    transition: {type: crossfade, duration: 500ms}
# end of score
"""


def tree(root, listen):
    for subdir in ("effects", "transitions", "playlists"):
        (root / subdir).mkdir(parents=True)
    (root / "effects/red.lua").write_text("return function() return 200,20,0,4 end")
    (root / "effects/blue.lua").write_text("return function() return 0,40,120,8 end")
    (root / "transitions/cascade.lua").write_text("return function(x,y) return 1-y end")
    (root / "transitions/pivot.shader.lua").write_text(
        "return function(x,y,z,u,p,from,to) return from.r,to.g,100*p,from.w+to.w end"
    )
    (root / "playlists/winter.yaml").write_text(WINTER)
    (root / "playlists/summer.yaml").write_text(
        "version: 1\nscenes:\n  - effect: blue\n    duration: 1s\n"
    )
    path = root / "meowlights.yaml"
    path.write_text(f"""version: 1
server:
  listen: "{listen}"
  fps: {FPS}
  read_only: false
  metrics: false
devices:
  fir:
    uid: fixture
    playlist: winter  # leave this here
    follow_playlist: false
""")
    return path


@contextmanager
def sandbox():
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        os.environ["HOME"] = os.environ["USERPROFILE"] = td
        os.environ["XDG_STATE_HOME"] = str(root / "xdg")
        os.environ["MEOWLIGHTS_DATA_DIR"] = str(root / "data")
        with socket.socket() as sock:
            sock.bind((LOOPBACK, 0))
            listen = f"{LOOPBACK}:{sock.getsockname()[1]}"
        yield CLI(Path(sys.argv[1]).resolve(), root), tree(root / "config", listen)


def pair(cli, role):
    invite, profile = cli.root / f"{role}.invite", cli.root / f"{role}.json"
    cli.admin("invite", "--role", role, "-o", invite)
    cli.run("pair", invite, "--profile", profile)
    return profile


def api(profile, status, **command):
    """Check actual status codes, including rejections independent of CLI validation."""
    p = json.loads(profile.read_bytes())
    host, port = p["endpoint"]["listen"].split(":")
    assert host == LOOPBACK
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_verify_locations(cadata=base64.b64decode(p["endpoint"]["certificate"]))
    with closing(http.client.HTTPSConnection(host, int(port), context=ctx, timeout=5)) as c:
        if command:
            auth = f"Bearer {p['id']}.{p['token']}"
            c.request("POST", "/v1/config", json.dumps(command), {"Authorization": auth})
        else:
            c.request("GET", "/metrics")
        response = c.getresponse()
        assert response.status == status, (command, response.status)
        raw = response.read()
        assert str(profile.parent).encode() not in raw
        return raw


def render(cli, path):
    capture = put(
        cli.root / "map.json",
        {
            "source": "2d",
            "synthesized": False,
            "coordinates": [{"x": 1, "y": 1}, {"x": 0, "y": 0}, {"x": 1, "y": 1}],
        },
    )

    def movie(name):
        out = cli.root / name
        report = cli.run(
            "config",
            "render",
            "--config",
            path,
            "--playlist",
            "winter",
            "--map",
            capture,
            "--export",
            out,
        )
        raw = (out / "movie.wrgb").read_bytes()
        assert len(raw) == 4 * FPS * 12 and report["frames"] == 4 * FPS
        assert report["wire_sha256"] == hashlib.sha256(raw).hexdigest()
        return raw

    wire = movie("lua")
    frames = [wire[i : i + 12] for i in range(0, len(wire), 12)]
    red, blue = bytes([4, 200, 20, 0]), bytes([8, 0, 40, 120])
    assert frames[0] == blue * 3 and frames[FPS // 2] == red + blue + red
    assert frames[FPS] == red * 3 and frames[FPS + FPS // 2] == bytes([12, 200, 40, 50]) * 3
    assert frames[2 * FPS] == red * 3  # cut, not the inherited cascade
    assert frames[3 * FPS] == red * 3
    assert frames[3 * FPS + FPS // 4] == bytes([6, 100, 30, 60]) * 3
    assert frames[3 * FPS + FPS // 2] == blue * 3
    print("PASS wrap, coincident LEDs, Lua mask and RGBW shader, cut and timed crossfade")

    assets = path.parent / "transitions"
    kit = Path("transitions")
    if (kit / "cascade.wasm").is_file():
        mask = assets / "cascade.lua"
        wasm = assets / "cascade.wasm"
        wasm.write_bytes((kit / wasm.name).read_bytes())
        source = mask.read_bytes()
        mask.unlink()
        assert movie("wasm-mask") == wire
        wasm.unlink()
        mask.write_bytes(source)
        print("PASS full Lua/WASM mask wire parity")
    if (kit / "dusk.shader.wasm").is_file():
        shader = assets / "pivot.shader.lua"
        source = shader.read_bytes()
        shader.write_bytes((kit / "dawn.shader.lua").read_bytes())
        dawn = movie("dawn")
        shader.unlink()
        wasm = assets / "pivot.shader.wasm"
        wasm.write_bytes((kit / "dusk.shader.wasm").read_bytes())
        assert movie("dusk") == dawn != wire
        wasm.unlink()
        shader.write_bytes(source)
        print("PASS full kit Lua/WASM shader wire parity")


def local(cli, path):
    def run(action, *args, bad=False):
        return cli.run("config", action, "--config", path, *args, bad=bad)

    root = path.parent
    score = root / "playlists/winter.yaml"
    original = path.read_text()
    run("check")
    for prefetch, bad in (
        ("50ms", False),
        ("10s", False),
        ("49ms", True),
        ("10001ms", True),
        ("1.5s", True),
        ("500", True),
    ):
        path.write_text(original.replace("server:\n", f"server:\n  prefetch: {prefetch}\n"))
        run("check", bad=bad)
    rt = original.replace(
        "follow_playlist: false", "follow_playlist: false\n    follow_rt: true"
    )
    path.write_text(rt)
    run("check")
    for bad in (
        rt.replace("follow_playlist: false", "follow_playlist: true"),
        rt.replace("    playlist: winter  # leave this here\n", ""),
    ):
        path.write_text(bad)
        run("check", bad=True)
    path.write_text(original)
    render(cli, path)
    for bad in (
        WINTER.replace("effect: red", "effect: ../effects/red"),
        WINTER.replace("type: pivot", "type: ../transitions/pivot"),
        WINTER.replace("version: 1", "version: 1\nversion: 1"),
    ):
        score.write_text(bad)
        run("check", bad=True)
    score.write_text(WINTER)
    # Both files are valid individually. Selection must not depend on lookup order.
    duplicate = root / "transitions/pivot.lua"
    duplicate.write_bytes((root / "transitions/cascade.lua").read_bytes())
    run("check", bad=True)
    duplicate.unlink()
    run("render", "--playlist", "../playlists/winter", bad=True)
    args = ("--id", "fir", "--playlist", "summer", "--if-revision")
    path.write_text(original.replace("  read_only: false\n", ""))
    locked = run("get")
    assert locked["read_only"]
    run("assign", *args, locked["revision"], bad=True)
    assert path.read_text() == original.replace("  read_only: false\n", "")
    path.write_text(original)
    rev = run("get")["revision"]
    score.write_text(WINTER + "# manual edit\n")
    run("assign", *args, rev, bad=True)
    current = run("get")
    assert current["revision"] != rev and path.read_text() == original
    assert set(current["playlists"]) == {"winter", "summer"}
    updated = run(
        "set-transition",
        "--playlist",
        "winter",
        "--scene-index",
        "3",
        "--type",
        "cut",
        "--if-revision",
        current["revision"],
    )
    assert updated["playlists"]["winter"]["scenes"][3]["transition"] == {"type": "cut"}
    assert run("get")["revision"] == updated["revision"] != current["revision"]
    assert path.read_text() == original
    expected = WINTER.replace("type: crossfade, duration: 500ms", "type: cut")
    assert score.read_text() == expected + "# manual edit\n"
    print(
        "PASS strict names, ambiguity, read-only default, comment conflict and surgical edit"
    )


def connected(cli, path):
    path.write_text(path.read_text().replace("server:\n", "server:\n  prefetch: 130ms\n"))
    opts = ("--config", path)
    cli.admin("init", *opts, "--tls")
    cli.admin("run", *opts, "--manage-devices", bad=True)
    cli.admin("run", *opts, "--follow-playlist", bad=True)
    cli.admin("run", *opts, "--fps", "24", bad=True)
    cli.admin("run", *opts, "--metrics", bad=True)

    def config(action, *args, bad=False):
        return cli.run("config", action, "--profile", cli.profile, *args, bad=bad)

    assign = ("--id", "fir", "--playlist", "summer", "--if-revision")
    with cli.server(*opts, "--read-only"):
        empty = cli.remote("status")
        assert empty["targets"] == [] and empty["config"]["needs_enrollment"] == ["fir"]
        api(cli.profile, 404)
        reader = pair(cli, "reader")
        cli.run("config", "get", "--profile", reader, bad=True)
        api(reader, 403, action="get")
        api(cli.profile, 400, action="get", path="../devices.json")
        current = config("get")
        assert current["read_only"] and current["devices"]["fir"]["uid"] == "fixture"
        before = path.read_bytes()
        config("assign", *assign, current["revision"], bad=True)
        assert path.read_bytes() == before
        print("PASS empty registry, operator vs reader, --read-only and disabled TLS metrics")

    path.write_text(path.read_text().replace("metrics: false", "metrics: true"))
    with controller(cli.root, "success") as (s, pin):
        with broadcast(pin) as fixture:
            # Local enrollment and YAML use different names for the same UID.
            cli.run(
                "device", "add", "fixture", "--id", "saved", "--state", cli.state, *fixture
            )
        assert s.sessions == 1 and not s.writes
        registry = cli.state / "devices.json"
        enrolled = registry.read_bytes()
        with cli.server(*opts, pair=False):
            assert b"meowlights_snapshot_timestamp_seconds" in api(cli.profile, 200)
            assert not config("get")["read_only"]
            assert not cli.remote("list")["revisions"]
            reloads(cli, path, s, config, assign)
            writable = path.read_text()
            target = cli.remote("--target", "fir", "status")
            path.write_text(writable.replace("130ms", "10s"))
            wait_for(
                "prefetch restart", lambda: cli.remote("status")["config"]["restart_required"]
            )
            assert cli.remote("--target", "fir", "status") == target
            path.write_text(writable)
            wait_for(
                "prefetch restored",
                lambda: not cli.remote("status")["config"]["restart_required"],
            )
            path.write_text(writable.replace("read_only: false", "read_only: true"))
            assert config("get")["runtime"]["read_only"]
            path.write_text(writable)
            locked = config("get")
            assert locked["read_only"] and not locked["server"]["read_only"]
            config("assign", *assign, locked["revision"], bad=True)
            assert path.read_text() == writable
            print("PASS observed read-only policy latches until restart")
        assert registry.read_bytes() == enrolled
        print("PASS loopback enrollment, enabled pinned TLS metrics, no registry overwrite")
        recorded_reload(cli, path, enrolled)
        sync_reload(cli, path, s, registry, enrolled)


def recorded_reload(cli, path, enrolled):
    root = path.parent
    capture = json.loads(enrolled)["devices"]["saved"]["layout"]
    original = put(cli.root / "original.json", capture)
    layout_id = cli.run("inspect", "--map", original)["layout"]
    (root / "layouts").mkdir()
    (root / "recordings").mkdir()
    put(root / "layouts" / f"{layout_id}.json", capture)
    clip = root / "recordings/clip.wrgb"
    clip.write_bytes(bytes([1, 2, 3, 4]) * len(capture["coordinates"]))
    score = root / "playlists/recorded.yaml"
    score.write_text(
        f"version: 1\nlayout: '{layout_id}'\nscenes:\n  - recording: clip\n    fps: 25\n    duration: 1s\n"
    )

    def recorded_revision():
        report = cli.run(
            "config", "render", "--config", path, "--playlist", "recorded", "--map", original
        )
        assert report["wire_sha256"] == hashlib.sha256(clip.read_bytes() * FPS).hexdigest()
        return report["score_sha256"]

    with cli.server("--config", path, pair=False):

        def approved():
            return cli.remote("--target", "fir", "status")["approved"][0]

        config = cli.run("config", "get", "--profile", cli.profile)
        cli.run(
            "config",
            "assign",
            "--profile",
            cli.profile,
            "--id",
            "fir",
            "--playlist",
            "recorded",
            "--if-revision",
            config["revision"],
        )
        current = approved()
        assert current["revision"] == current["score_sha256"] == recorded_revision()
        assert current["source"] == "local_show" and not cli.remote("list")["revisions"]
        clip.write_bytes(b"bad frame")
        wait_for("broken clip", lambda: cli.remote("status")["config"]["reload_failed"])
        assert approved() == current
        clip.write_bytes(bytes([4, 3, 2, 1]) * len(capture["coordinates"]))
        expected = recorded_revision()
        assert expected != current["revision"]
        wait_for("new clip", lambda: approved()["revision"] == expected)
        assert approved()["score_sha256"] == expected
    print("PASS recorded YAML, private enrollment, invalid clip recovery and reload")


def sync_reload(cli, path, s, registry, enrolled):
    # The second output must reject play before attempting a connection.
    devices = json.loads(enrolled)
    wall = json.loads(enrolled)["devices"]["saved"]
    wall["pin"].update(uid="other", ip="127.0.0.2")
    devices["devices"]["wall"] = wall
    put(registry, devices)
    group = (
        path.read_text().split("devices:")[0]
        + """devices:
  fir: {uid: fixture, sync: pair, playlist: winter}
  wall: {uid: other, sync: pair, playlist: winter}
"""
    )
    path.write_text(group)

    def summary():
        return cli.remote("status")["config"]

    with cli.server("--config", path, pair=False):
        fir = cli.remote("--target", "fir", "status")
        wall = cli.remote("--target", "wall", "status")
        swapped = group.replace("fixture", "temp").replace("other", "fixture")
        path.write_text(swapped.replace("temp", "other"))
        wait_for("pin swap needs restart", lambda: summary()["restart_required"])
        path.write_text(group)
        wait_for("original pins restored", lambda: not summary()["restart_required"])
        frame_count = len(s.frames)
        session = cli.remote(
            "--target",
            "fir",
            "play",
            fir["approved"][0]["revision"],
            "--instance",
            fir["instance"],
        )["session"]
        wait_for("group playback", lambda: len(s.frames) > frame_count + 2)
        path.write_text(group.replace("uid: other", "uid: missing"))
        wait_for("group draining", lambda: summary()["pending"] == ["fir", "wall"])
        cli.remote(
            "--target",
            "wall",
            "play",
            wall["approved"][0]["revision"],
            "--instance",
            wall["instance"],
            bad=True,
        )
        assert cli.remote("--target", "fir", "status")["session"] == session
        cli.remote("--target", "fir", "stop", session)
        wait_for("group removed", lambda: not cli.remote("status")["targets"])
    print("PASS UID swap requires restart; incomplete group drains without new starts")

    # Lose contact at the last preflight read and stay offline through reload.
    # No RT was acquired, so neither the lease nor the peer may get stuck.
    s.case, s.maps = "offline_preflight", 0
    before = len(s.writes), len(s.frames)
    path.write_text(group.replace("uid: fixture", "uid: fixture, follow_playlist: true"))
    with cli.server("--config", path, pair=False):
        peer = cli.remote("--target", "wall", "status")["instance"]
        observe(s, "playlist")
        observe(s, "off")
        observe(s, "playlist")
        wait_for(
            "failed preflight",
            lambda: s.maps == 2 and b"503" in (cli.root / "server.log").read_bytes(),
        )
        path.write_text(group)
        wait_for(
            "peer replacement",
            lambda: cli.remote("--target", "wall", "status")["instance"] != peer,
        )
        assert not cli.remote("--target", "fir", "status")["following"]
        assert not summary()["pending"]
    assert before == (len(s.writes), len(s.frames))
    print("PASS failed preflight without RT ownership allows group replacement")


def reloads(cli, path, s, config, assign):
    def target(*args, bad=False):
        return cli.remote("--target", "fir", *args, bad=bad)

    def status():
        return target("status")

    def render_report(playlist):
        capture = put(cli.root / "spruce.json", layout)
        return cli.run(
            "config", "render", "--config", path, "--playlist", playlist, "--map", capture
        )

    old = status()
    [approval] = old["approved"]
    assert old["live"] and old["state"] == "idle" and not s.writes
    assert approval["fps"] == FPS and approval["prefetch_frames"] == 3  # ceil(.130 * 16)
    original_winter = render_report("winter")
    assert approval["revision"] == original_winter["revision"]
    assert approval["score_sha256"] == original_winter["score_sha256"]
    score = path.parent / "playlists/winter.yaml"
    source = score.read_text()
    rev = config("get")["revision"]
    broken = source.replace("type: pivot", "type: missing")
    score.write_text(broken)
    wait_for("failed reload warning", lambda: cli.remote("status")["config"]["reload_failed"])
    config("assign", *assign, rev, bad=True)
    assert score.read_text() == broken
    assert status()["instance"] == old["instance"] and status()["approved"] == [approval]
    score.write_text(source.replace("type: pivot", "type: crossfade"))
    winter = render_report("winter")
    assert winter["revision"] != approval["revision"]
    assert winter["wire_sha256"] != original_winter["wire_sha256"]
    wait_for("idle reload", lambda: status()["approved"][0]["revision"] == winter["revision"])
    active = status()
    assert active["instance"] != old["instance"] and not s.writes
    api(cli.profile, 409, action="assign", id="fir", playlist="summer", if_revision=rev)
    recovered = config("get")
    assert (
        not recovered["runtime"]["reload_failed"]
        and not recovered["runtime"]["needs_enrollment"]
    )
    current = recovered["revision"]
    assert current != rev
    print("PASS invalid reload keeps last approval, idle reload, HTTP 409 on stale write")

    revision = active["approved"][0]["revision"]
    session = target("play", revision, "--instance", active["instance"])["session"]
    wait_for("loopback UDP", lambda: len(s.frames) > 3)
    before, original = score.read_bytes(), path.read_text()
    changed = config("assign", *assign, current)
    assert changed["devices"]["fir"]["playlist"] == "summer"
    assert changed["runtime"]["pending"] == ["fir"]
    assert changed["revision"] == config("get")["revision"] != current
    assert score.read_bytes() == before
    assert path.read_text() == original.replace("playlist: winter", "playlist: summer")
    count = len(s.frames)
    wait_for("old session still advancing", lambda: len(s.frames) > count + FPS)
    assert status()["session"] == session and status()["instance"] == active["instance"]
    target("stop", session)
    summer = render_report("summer")
    wire = bytes([8, 0, 40, 120]) * len(layout["coordinates"]) * FPS
    assert summer["wire_sha256"] == hashlib.sha256(wire).hexdigest()
    wait_for(
        "deferred switch", lambda: status()["approved"][0]["revision"] == summer["revision"]
    )
    new = status()
    assert new["state"] == "idle" and new["instance"] != active["instance"]
    assert cli.remote("status")["config"]["pending"] == []
    target("play", new["approved"][0]["revision"], "--instance", active["instance"], bad=True)
    assert status()["state"] == "idle" and s.mode == "playlist" and s.position == 1
    print("PASS lossless assignment, active session preserved, idle swap and stale instance")


def effect_list(cli, path):
    path.write_text(
        path.read_text()
        .replace("follow_playlist: false", "follow_rt: true")
        .replace("read_only: false", "read_only: true")
    )
    # Fixed blue base; red and green are visible only with non-default seeds.
    (path.parent / "playlists/winter.yaml").write_text(
        "version: 1\nscenes:\n  - {effect: red, duration: 1s}\n  - {effect: green, duration: 1s}\n"
    )
    (path.parent / "effects/red.lua").write_text(
        "return function(x,y,z,u,t,seed) if seed==13 and t>0.5 then error('late') end "
        "if seed==42 then return 90,0,0,0 end return 0,0,90,0 end"
    )
    (path.parent / "effects/green.lua").write_text(
        "return function(x,y,z,u,t,seed) if seed==7 then return 0,90,0,0 end return 0,0,90,0 end"
    )
    opts = ("--config", path)
    cli.admin("init", *opts, "--tls")
    action = "targets/fir/play_effects"
    with controller(cli.root, "success") as (s, pin):
        with broadcast(pin) as fixture:
            cli.run("device", "add", "fixture", "--id", "fir", "--state", cli.state, *fixture)
        s.mode = "rt"
        with cli.server(*opts):

            def status():
                return cli.remote("--target", "fir", "status")

            wait_for("base show", lambda: len(s.frames) >= 3)
            before = status()
            assert before["playable_effects"] == ["green", "red"]
            pinning = {k: before[k] for k in ("instance", "session")}
            red = dict(effect="red", seconds=1, seed=42)
            green = dict(effect="green", seconds=1, seed=7)
            body = dict(**pinning, effects=[red, green])
            for role in ("author", "reader"):
                request(pair(cli, role), action, expected=(403,), **body)
            for k in pinning:
                request(cli.profile, action, expected=(409,), **(body | {k: "stale"}))
            for cues in (
                [],
                [red] * 17,
                [red, dict(red, seconds=120)],
                [dict(red, seconds=0)],
                [red, dict(red, effect="blue")],
                [dict(red, effect="../red")],
                [red, dict(red, seed=13)],
            ):
                request(cli.profile, action, expected=(409,), **pinning, effects=cues)
            for invalid in (
                dict(red, extra=True),
                dict(red, seed=-1),
                dict(red, seconds=1.5),
            ):
                request(cli.profile, action, expected=(400,), **pinning, effects=[invalid])
            assert all(frame[:4] == bytes([0, 0, 0, 90]) for _, frame in s.frames)
            started = len(s.frames)
            reply = json.loads(request(cli.profile, action, **body))
            assert reply["effects"] == [red, green] and reply["seconds"] == 2
            request(cli.profile, action, expected=(409,), **body)
            wait_for("base resumed", lambda: not status()["effects_busy"])
            wait_for("blue again", lambda: s.frames[-1][1][3] == 90)
            colors = [frame[:4].index(90) for _, frame in s.frames[started:]]
            assert colors.count(1) >= FPS // 2 and colors.count(2) >= FPS // 2, colors
            middle = colors[colors.index(1) :]
            assert middle == sorted(middle) and middle[-1] == 3, colors
            assert status()["session"] == before["session"] and s.writes == ["led/rt/frame"]
            # Revoking a different operator cancels just the temporary list.
            other = cli.root / "guest.json"
            invite = cli.root / "guest.invite"
            cli.admin("invite", "--role", "operator", "-o", invite)
            cli.run("pair", invite, "--profile", other)
            cues = [dict(red, seconds=10), dict(effect="red", seconds=1)]
            reply = json.loads(request(other, action, **pinning, effects=cues))
            assert 0 <= reply["effects"][1]["seed"] <= 0xFFFFFFFF
            wait_for("guest preview", lambda: s.frames[-1][1][1] == 90)
            cli.admin("revoke", json.loads(other.read_bytes())["id"])
            wait_for("guest preview revoked", lambda: not status()["effects_busy"], timeout=4)
            assert status()["session"] == before["session"]
            request(cli.profile, action, **body)
            observe(s, "off")
            wait_for("idle", lambda: status()["state"] == "idle")
            request(cli.profile, action, expected=(409,), **body)
            observe(s, "rt")
            wait_for("replacement session", lambda: status()["state"] == "playing")
            assert status()["session"] != before["session"] and not status()["effects_busy"]
            request(cli.profile, action, expected=(409,), **body)
            assert s.writes == ["led/rt/frame"] * 2
    print(
        "PASS operator cue order over UDP, atomic rejection, auto-return, revocation and RT exit"
    )


def follow_rt(cli, path):
    path.write_text(
        path.read_text()
        .replace("server:\n", "server:\n  prefetch: 50ms\n")
        .replace("playlist: winter", "playlist: summer")
        .replace("follow_playlist: false", "follow_rt: true")
    )
    opts = ("--config", path)
    cli.admin("init", *opts, "--tls")
    with controller(cli.root, "success") as (s, pin):
        with broadcast(pin) as fixture:
            cli.run("device", "add", "fixture", "--id", "fir", "--state", cli.state, *fixture)
        reads = list(s.playlist_reads)  # Enrollment is not part of following.
        assert not s.writes and not s.frames

        def target(*args):
            return cli.remote("--target", "fir", *args)

        def at(state):
            report = target("status")
            assert report["following"] is True and report["follow_rt"] is True, report
            return report if report["state"] == state else None

        def idle(mode, polls=2):
            wait_for(f"idle in {mode}", lambda: at("idle"))
            start = len(s.mode_reads)
            # Use a fresh poll as a barrier before sampling the UDP receiver.
            wait_for(f"idle {mode} poll", lambda: s.mode_reads[start:].count(mode) >= 1)
            frames = len(s.frames)
            wait_for(
                f"continued {mode} polls", lambda: s.mode_reads[start:].count(mode) >= polls
            )
            assert at("idle") and len(s.frames) == frames
            assert s.mode_reads[-1] == s.mode == mode

        def playing(start, starts):
            active = wait_for("RT follower playing", lambda: at("playing"))
            assert active["controller_mode"] == s.mode_reads[-1] == "rt"
            assert active["approved"][0]["prefetch_frames"] == 2  # minimum at 16 fps
            wait_for("RT UDP frames", lambda: len(s.frames) >= start + 3)
            wire = bytes([8, 0, 40, 120]) * len(layout["coordinates"])
            assert not s.udp_before_bootstrap and s.first == wire
            assert all(frame == wire for _, frame in s.frames[start:])
            assert s.writes == ["led/rt/frame"] * starts, s.writes
            current = at("playing")
            assert current and current["session"] == active["session"]
            return active["session"]

        s.mode = "rt"
        with cli.server(*opts):
            startup = playing(0, 1)
            # Lose HTTP longer than the old two-GET budget. The receiver must
            # still get frames, without a new bootstrap or a clock reset.
            frames = len(s.frames)
            s.rt_faults = [1.5, 1.5, 503, 503]
            wait_for("two timeouts and two 503s", lambda: not s.rt_faults)
            polls = len(s.mode_reads)
            wait_for("HTTP recovery", lambda: len(s.mode_reads) > polls)
            received = len(s.frames) - frames
            assert received >= FPS * 3 and at("playing"), received
            assert playing(frames, 1) == startup
            print(f"PASS {received} UDP frames through timeouts and 503s, same RT session")
            s.rt_faults = [503] * 100
            wait_for("mode unavailable", lambda: len(s.rt_faults) <= 97)
            observe(s, "off")
            s.rt_faults = []
            idle("off")
            observe(s, "movie")
            idle("movie")
            observe(s, "playlist")
            idle("playlist", polls=9)  # Beyond the legacy playlist stability interval.
            assert s.writes == ["led/rt/frame"]

            frames = len(s.frames)
            observe(s, "rt")
            later = playing(frames, 2)
            assert later != startup
            instance = target("status")["instance"]
            summer = path.parent / "playlists/summer.yaml"
            summer.write_text(summer.read_text().replace("1s", "2s"))
            wait_for(
                "pending RT replacement",
                lambda: cli.remote("status")["config"]["pending"] == ["fir"],
            )
            s.rt_faults = [503] * 100
            wait_for("stop during recovery", lambda: len(s.rt_faults) <= 97)
            target("stop", later)
            wait_for("stopped without waiting for HTTP", lambda: at("idle"), timeout=3)
            s.rt_faults = []
            wait_for("new RT worker", lambda: target("status")["instance"] != instance)
            idle("rt")
            assert s.writes == ["led/rt/frame"] * 2

            observe(s, "off")
            idle("off")
            frames = len(s.frames)
            observe(s, "rt")
            third = playing(frames, 3)
            assert third not in (startup, later)
            maps = s.maps
            started = time.monotonic()
            s.rt_faults = [503] * 100
            wait_for("bounded RT outage", lambda: at("idle"), timeout=14)
            elapsed = time.monotonic() - started
            assert 9.5 <= elapsed <= 13 and 70 < len(s.rt_faults) < 97, elapsed
            frames = len(s.frames)
            s.rt_faults = []
            assert playing(frames, 4) != third and s.maps == maps + 2
            print(f"PASS RT outage bounded at {elapsed:.2f}s; verified a fresh session")
            # A permanent HTTP error must neither be retried nor re-arm RT.
            s.rt_faults = [400]
            idle("rt")
            assert not s.rt_faults and len(s.writes) == 4
            observe(s, "off")
            frames = len(s.frames)
            observe(s, "rt")
            playing(frames, 5)
        assert (s.mode, s.position) == ("rt", 1)
        assert s.writes == ["led/rt/frame"] * 5 and s.playlist_reads == reads
        print(
            "PASS follow_rt startup, manual exit, no playlist takeover, exact stop and shutdown"
        )

        s.layout = {**layout, "coordinates": layout["coordinates"][::-1]}
        baseline = (s.maps, len(s.writes), len(s.frames))
        with cli.server(*opts, pair=False):
            wait_for(
                "RT preflight layout mismatch",
                lambda: (
                    s.maps > baseline[0]
                    and b"ordered layout mismatch" in (cli.root / "server.log").read_bytes()
                ),
            )
            idle("rt")
        assert (s.mode, s.position) == ("rt", 1)
        assert (len(s.writes), len(s.frames)) == baseline[1:] and s.playlist_reads == reads
        print("PASS follow_rt fails closed on a preflight layout mismatch")


def broken_enrollment(cli, path):
    cli.admin("init", "--config", path, "--tls")
    with cli.server("--config", path):
        original = path.read_text()
        active = cli.remote("status")["config"]["revision"]
        registry = cli.state / "devices.json"
        registry.write_text("{")
        wait_for("bad registry", lambda: cli.remote("status")["config"]["reload_failed"])
        path.write_text(original + "# pending edit\n")
        current = cli.run("config", "get", "--profile", cli.profile)
        assert current["revision"] == cli.run("config", "get", "--config", path)["revision"]
        assert current["revision"] != active == current["runtime"]["revision"]
        assert current["runtime"]["reload_failed"]
        api(
            cli.profile,
            409,
            action="assign",
            id="fir",
            playlist="summer",
            if_revision=current["revision"],
        )
        assert path.read_text() == original + "# pending edit\n"
        path.write_text(original.replace("read_only: false", "read_only: true"))
        wait_for("read-only latch", lambda: cli.remote("status")["config"]["read_only"])
        path.write_text(original)
        registry.unlink()
        wait_for(
            "registry recovery", lambda: not cli.remote("status")["config"]["reload_failed"]
        )
        assert cli.run("config", "get", "--profile", cli.profile)["read_only"]
        api(
            cli.profile, 403, action="assign", id="fir", playlist="summer", if_revision=active
        )
    print("PASS YAML reads and read-only latch survive enrollment failure")


def long_playlist(cli, path):
    path.write_text(path.read_text().replace("fps: 16", "fps: 60"))
    score = path.parent / "playlists/winter.yaml"
    score.write_text("version: 1\nscenes:\n  - effect: red\n    duration: 3600s\n")
    revision = cli.run("config", "get", "--config", path)["revision"]
    cli.run("config", "check", "--config", path, bad=True)
    cli.admin("init", "--config", path)
    with cli.server("--config", path):
        assert cli.run("config", "get", "--profile", cli.profile)["revision"] == revision
    print("PASS local and remote get agree beyond the offline render limit")


if __name__ == "__main__":
    with sandbox() as (cli, path):
        broken_enrollment(cli, path)
    with sandbox() as (cli, path):
        long_playlist(cli, path)
    with sandbox() as (cli, path):
        local(cli, path)
        connected(cli, path)
    with sandbox() as (cli, path):
        effect_list(cli, path)
    with sandbox() as (cli, path):
        follow_rt(cli, path)
