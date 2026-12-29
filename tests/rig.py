"""Multi-output HTTPS, playback and clock integration. Synthetic loopback only."""

import base64
import hashlib
import http.client
import json
import os
import ssl
import sys
import tempfile
from contextlib import closing
from itertools import groupby
from pathlib import Path

from follow import CLI, LOOPBACK, controller, observe, put, quiet, wait_for
from player import count, layout

FPS = 20
WAVE = "return function(x,y,z,u,t) return 100*y,80*u,20*t,5 end"
WALL_LEDS = 48


def studio_rig(root):
    """Two independent players with different geometry and portable approvals."""
    put(
        root / "wall.map.json",
        {
            **layout,
            "source": "2d",
            "coordinates": layout["coordinates"][:WALL_LEDS],
            "note": "private-marker",
        },
    )
    for name, source in (("fir", WAVE), ("wall", "return function() return 7,9,0,1 end")):
        put(
            root / f"{name}.json",
            {
                "version": 1,
                "effects": {"wave.lua": source},
                "playlist": {"scenes": [{"file": "wave.lua", "seconds": 1}]},
            },
        )
    return put(
        root / "rig.json",
        {
            "version": 1,
            "targets": [
                {"id": "fir", "allow": ["fir.json"]},
                {"id": "wall-2", "map": "wall.map.json", "allow": ["wall.json"]},
            ],
        },
    )


def request(profile, action, *, expected=(200,), **body):
    """Exercise the wire contract independently of client-side target checks."""
    p = json.loads(profile.read_bytes())
    host, port = p["endpoint"]["listen"].split(":")
    assert host == LOOPBACK
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_verify_locations(cadata=base64.b64decode(p["endpoint"]["certificate"]))
    with closing(http.client.HTTPSConnection(host, int(port), context=ctx, timeout=5)) as c:
        if action == "metrics":
            c.request("GET", "/metrics")
        else:
            auth = f"Bearer {p['id']}.{p['token']}"
            c.request("POST", f"/v1/{action}", json.dumps(body), {"Authorization": auth})
        response = c.getresponse()
        assert response.status in expected, (action, response.status)
        raw = response.read()
        assert b"private-marker" not in raw and str(profile.parent).encode() not in raw
        return raw


def metrics(cli, *, revisions=1):
    text = request(cli.profile, "metrics").decode()
    samples = {}
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        key, value = line.split()
        assert key not in samples, key
        samples[key] = float(value)
    assert samples["meowlights_library_revisions"] == revisions
    assert samples["meowlights_snapshot_timestamp_seconds"] > 0
    assert "meowlights_playing" not in samples and "meowlights_frames_total" not in samples
    return samples


def independent(cli):
    root = cli.root
    manifest = studio_rig(root)
    cli.init()
    with cli.server("--rig", manifest, "--fps", str(FPS), "--metrics"):
        status = cli.remote("status")
        assert status["role"] == "operator" and len(status["targets"]) == 2
        targets = {s["id"]: s for s in status["targets"]}
        assert set(targets) == {"fir", "wall-2"}
        assert targets["fir"]["instance"] != targets["wall-2"]["instance"]
        assert str(root) not in json.dumps(status) and "private-marker" not in json.dumps(
            status
        )
        for name, leds in (("fir", count), ("wall-2", WALL_LEDS)):
            s = targets[name]
            assert s == cli.remote("--target", name, "status")
            assert s["sync"] is None and not s["live"] and not s["following"]
            assert s["state"] == "idle" and s["target"]["leds"] == leds
            assert s["target"]["simulated"] == (name == "fir")
            geometry = request(cli.profile, f"targets/{name}/geometry")
            assert len(json.loads(geometry)["coordinates"]) == leds
            assert hashlib.sha256(geometry).hexdigest() == s["target"]["map_sha256"]
            [approved] = s["approved"]
            assert (
                approved["fps"] == FPS and approved["map_sha256"] == s["target"]["map_sha256"]
            )

        fir, wall = targets["fir"], targets["wall-2"]
        rev = fir["approved"][0]["revision"]
        other = wall["approved"][0]["revision"]
        assert rev != other and cli.remote("list")["revisions"] == []
        invite, author = root / "author.invite", root / "author.json"
        cli.admin("invite", "--role", "author", "-o", invite)
        cli.run("pair", invite, "--profile", author)
        assert (
            cli.run("remote", "--profile", author, "push", root / "fir.json")["revision"]
            == rev
        )
        assert cli.remote("list")["revisions"] == [rev]
        copy = root / "copy.json"
        cli.remote("pull", rev, "-o", copy)
        assert cli.run("project", copy)["revision"] == rev

        play = ("play", rev, "--instance", fir["instance"])
        body = dict(revision=rev, instance=fir["instance"])
        for action in ("geometry", "targets/missing/geometry", "targets/fir/list"):
            request(cli.profile, action, expected=(400, 404))
        for action in ("play", "targets/missing/play"):
            request(cli.profile, action, expected=(400, 404), **body)
        request(author, "targets/fir/play", expected=(403,), **body)
        cli.remote(*play, bad=True)
        cli.remote("--target", "fir", "list", bad=True)
        for name in ("missing", "fir/../wall-2"):
            cli.remote("--target", name, "status", bad=True)
        cli.remote("--target", "missing", *play, bad=True)
        cli.remote("--target", "fir", "play", rev, "--instance", wall["instance"], bad=True)
        cli.remote(
            "--target", "wall-2", "play", rev, "--instance", wall["instance"], bad=True
        )
        assert all(t["state"] == "idle" for t in cli.remote("status")["targets"])

        first = cli.remote("--target", "fir", *play)["session"]
        wait_for(
            "fir playing",
            lambda: cli.remote("--target", "fir", "status")["state"] == "playing",
        )
        m = metrics(cli)
        assert m['meowlights_playing{target="fir"}'] == 1
        assert m['meowlights_frames_total{target="fir"}'] > 0
        assert (
            m['meowlights_playing{target="wall-2"}']
            == m['meowlights_frames_total{target="wall-2"}']
            == 0
        )
        second = cli.remote(
            "--target", "wall-2", "play", other, "--instance", wall["instance"]
        )["session"]
        assert second != first
        wait_for(
            "both playing",
            lambda: all(t["state"] == "playing" for t in cli.remote("status")["targets"]),
        )
        request(author, "targets/fir/stop", expected=(403,), session=first)
        request(cli.profile, "stop", expected=(400, 404), session=first)
        cli.remote("stop", first, bad=True)
        cli.remote("--target", "wall-2", "stop", first, bad=True)
        cli.remote("--target", "missing", "stop", first, bad=True)
        assert cli.remote("--target", "fir", "stop", first)["state"] == "idle"
        cli.remote("--target", "fir", "stop", first, bad=True)
        after = metrics(cli)
        assert after['meowlights_playing{target="fir"}'] == 0
        assert after['meowlights_playing{target="wall-2"}'] == 1
        assert after['meowlights_frames_total{target="wall-2"}'] > 0
        assert cli.remote("--target", "wall-2", "stop", second)["state"] == "idle"

    # Keep the grant and approval across restart, but remove a target. Even a
    # one-output rig still requires an explicit ID and a fresh instance.
    put(manifest, {"version": 1, "targets": [{"id": "fir", "allow": ["fir.json"]}]})
    with cli.server("--rig", manifest, pair=False):
        [current] = cli.remote("status")["targets"]
        assert current["id"] == "fir" and current["instance"] != fir["instance"]
        cli.remote("--target", "wall-2", "status", bad=True)
        cli.remote("--target", "fir", *play, bad=True)
        cli.remote("play", rev, "--instance", current["instance"], bad=True)
        assert cli.remote("--target", "fir", "status")["state"] == "idle"
    print("PASS explicit routing, roles, shared library, independent sessions and metrics")


def invalid(cli, follow, manual):
    root = cli.root
    path = root / "invalid.json"

    def reject(targets, *flags, **fields):
        put(path, {"version": 1, "targets": targets, **fields})
        cli.admin("run", "--rig", path, *flags, bad=True)

    reject([])
    reject([{"id": f"t{i}"} for i in range(33)])
    reject([{"id": "a"}], version=2)
    reject([{"id": "a"}], extra=True)
    reject([{"id": "a", "extra": True}])
    reject([{}])
    reject([{"id": "a"}, {"id": "a"}])
    for name in ("", "NotLower", "1a", "a/b", "a" * 33):
        reject([{"id": name}])
        reject([dict(follow, sync=name), dict(manual, sync=name)])
    reject([follow])  # Singleton group.
    reject([follow, dict(manual, allow_show=["short.json"])])
    reject([follow, dict(manual, allow_show=["manual.json", "follow.json"])])
    reject([follow, {"id": "empty", "sync": "duet"}])
    reject([{"id": "auto", "follow_playlist": True, "allow_show": ["follow.json"]}])
    reject([{"id": "unapproved", "map": manual["map"], "device": manual["device"]}])
    reject([{"id": "unmapped", "allow_show": ["manual.json"], "device": manual["device"]}])
    for flags in (
        ("--map", root / manual["map"]),
        ("--device", root / manual["device"]),
        ("--allow-show", root / "manual.json"),
        ("--allow", root / "fir.json"),
        ("--follow-playlist",),
    ):
        reject([follow, manual], *flags)

    # The first member would start polling immediately. A collision on the
    # second must invalidate the entire manifest before even the first GET.
    a, b = [json.loads((root / t["device"]).read_bytes()) for t in (follow, manual)]
    for field in ("uid", "http_port", "udp_port"):
        assert a[field] != b[field]
        pin = put(root / "duplicate.json", {**b, field: a[field]})
        reject([follow, dict(manual, device=pin.name)])


def synced(cli):
    root = cli.root
    cli.init()
    studio_rig(root)
    (root / "phase.lua").write_text(
        "return function(x,y,z,u,t,seed) return 20*t,seed,0,0 end"
    )
    for name, seconds, seed in (("manual", 10, 11), ("follow", 10, 22), ("short", 1, 33)):
        put(
            root / f"{name}.json",
            {"scenes": [{"file": "phase.lua", "seconds": seconds, "seed": seed}]},
        )
    reverse = {**layout, "coordinates": layout["coordinates"][::-1]}
    (root / "auto").mkdir()
    (root / "manual").mkdir()
    with (
        controller(root / "auto", "rig", uid="auto-pin", capture=reverse) as (auto, auto_pin),
        controller(root / "manual", "rig", uid="manual-pin") as (manual, manual_pin),
    ):
        follower = dict(
            id="auto",
            map=put(root / "auto.map", reverse).name,
            device=auto_pin.relative_to(root).as_posix(),
            allow_show=["follow.json"],
            follow_playlist=True,
            sync="duet",
        )
        leader = dict(
            id="manual",
            map=put(root / "manual.map", layout).name,
            device=manual_pin.relative_to(root).as_posix(),
            allow_show=["manual.json"],
            sync="duet",
        )
        invalid(cli, follower, leader)
        assert auto.contacts == manual.contacts == 0 and not auto.frames and not manual.frames
        print("PASS invalid manifests and duplicate pins rejected before contact")
        path = put(root / "rig.json", {"version": 1, "targets": [follower, leader]})
        with cli.server("--rig", path, "--fps", str(FPS)):

            def status(name):
                return cli.remote("--target", name, "status")

            a, b = status("auto"), status("manual")
            assert a["sync"] == b["sync"] == "duet" and a["live"] and b["live"]
            assert a["following"] and not b["following"]
            assert a["target"]["map_sha256"] != b["target"]["map_sha256"]
            cli.remote(
                "--target",
                "auto",
                "play",
                a["approved"][0]["revision"],
                "--instance",
                a["instance"],
                bad=True,
            )
            assert not manual.contacts
            play = (
                "--target",
                "manual",
                "play",
                b["approved"][0]["revision"],
                "--instance",
                b["instance"],
            )
            session = cli.remote(*play)["session"]
            wait_for("manual UDP", lambda: len(manual.frames) >= 3)
            quiet(auto)
            observe(auto, "off")
            observe(auto, "playlist")
            wait_for("late follower UDP", lambda: len(auto.frames) >= 3)
            # Red encodes seconds * 20. The confirmed edge takes at least 3s;
            # both the initial HTTP frame and UDP must skip the dark intro.
            assert auto.first[1] >= 50 and auto.frames[0][1][1] >= 50
            assert manual.frames[0][1][1] < 20
            for s, seed in ((manual, 11), (auto, 22)):
                assert s.first[2] == seed and all(frame[2] == seed for _, frame in s.frames)
            for _ in range(2):
                # Compare the actual streams with half a second of slack, not
                # packet arrival order or a sub-frame scheduling deadline.
                red = auto.frames[-1][1][1]
                assert abs(red - manual.frames[-1][1][1]) <= 10
                wait_for(
                    "advancing phase", lambda start=red: auto.frames[-1][1][1] >= start + 5
                )
            assert status("auto")["state"] == "playing"
            writes = list(auto.writes)
            observe(auto, "movie")
            wait_for("override", lambda: status("auto")["state"] == "idle")
            assert auto.mode == "movie" and auto.writes == writes
            before = len(manual.frames)
            wait_for("uninterrupted sibling UDP", lambda: len(manual.frames) > before + 3)
            assert status("manual")["session"] == session and manual.mode == "rt"
            cli.remote("--target", "manual", "stop", session)
            assert (manual.mode, manual.position) == ("playlist", 1)
            # Last exit resets the epoch, even though the follower stays armed.
            previous = manual.sessions
            again = cli.remote(*play)["session"]
            wait_for("new epoch", lambda: manual.frames[-1][0] > previous)
            assert manual.first[1] < 20 and manual.frames[-1][1][1] < 20
            cli.remote("--target", "manual", "stop", session, bad=True)
            cli.remote("--target", "manual", "stop", again)
    print("PASS synchronized HTTP/UDP late join, independent override and epoch reset")


def variations(cli):
    root = cli.root
    cli.init()
    capture = put(root / "map.json", layout)
    # Encode the entire u32, not just a color that can collide between laps.
    (root / "seed.lua").write_text(
        "return function(x,y,z,u,t,n) return n%256, math.floor(n/256)%256, "
        "math.floor(n/65536)%256, math.floor(n/16777216)%256 end"
    )
    score = put(
        root / "variations.json",
        {
            "scenes": [
                {"file": "seed.lua", "seconds": 1, "seed": "iteration"},
                {"file": "seed.lua", "seconds": 1, "seed": "session"},
            ]
        },
    )
    with controller(root, "rig") as (s, pin):
        with cli.server(
            "--allow-show", score, "--map", capture, "--device", pin, "--fps", str(FPS)
        ):
            o = cli.remote("status")
            args = ("play", o["approved"][0]["revision"], "--instance", o["instance"])
            session = cli.remote(*args)["session"]
            wait_for("two seed laps", lambda: len(s.frames) >= 4 * FPS)
            # Count contiguous runs on the wire, tolerating dropped slots.
            runs = [key for key, _ in groupby(frame[:4] for _, frame in s.frames)]
            assert len(runs) >= 4 and runs[0] != runs[2] and runs[1] == runs[3], runs
            cli.remote("stop", session)
            roots = {runs[0]}
            for _ in range(2):
                index = len(s.frames)
                session = cli.remote(*args)["session"]
                wait_for("fresh playback", lambda index=index: len(s.frames) > index + 2)
                roots.add(s.frames[-1][1][:4])
                cli.remote("stop", session)
            assert len(roots) > 1
    print("PASS iteration varies per lap, session stays stable and playback renews seeds")


def legacy(cli):
    cli.init()
    with cli.server():
        assert "targets" not in cli.remote("status")
        cli.remote("--target", "fir", "status", bad=True)
        request(cli.profile, "targets/fir/status", expected=(400, 404))
    print("PASS legacy server rejects named routes")


def streaming(cli):
    root = cli.root
    cli.init()
    capture = put(root / "map.json", layout)
    score = root / "score.json"
    fps, seconds = 30, 3600
    good = {"file": "good.lua", "seconds": 1}
    (root / "good.lua").write_text("return function() return 0,0,80,0 end")
    (root / "bad.lua").write_text("return function() missing_at_smoke() end")
    (root / "bad.shader.lua").write_text("return function() missing_at_smoke() end")
    with controller(root, "streaming") as (s, pin):
        rig = put(
            root / "rig.json",
            {
                "version": 1,
                "targets": [
                    dict(id="fir", map=capture.name, device=pin.name, allow_show=[score.name])
                ],
            },
        )
        opts = ("--rig", rig, "--fps", str(fps), "--metrics")
        for scenes in (
            [dict(good, file="bad.lua")],
            [good, dict(good, fade_ms=500, transition={"file": "bad.shader.lua"})],
        ):
            put(score, {"scenes": scenes})
            cli.admin("run", *opts, bad=True)
            assert s.contacts == 0

        put(score, {"scenes": [dict(good, seconds=seconds)]})
        cli.run("show", score, "--map", capture, "--fps", str(fps), bad=True)

        # Fail after the default lookahead, then fail a shader independently.
        # A bad transition must not suppress a healthy incoming scene.
        (root / "green.lua").write_text("return function() return 0,70,0,0 end")
        (root / "late.shader.lua").write_text(
            "return function(x,y,z,u,p,from,to) "
            "if p > 0.3 then late_shader_error() end return 0,0,80,0 end"
        )
        (root / "late.lua").write_text(
            "return function(x,y,z,u,t) "
            "if t >= 3 and t < 4 then missing_late() end "
            "return 60, t >= 4 and 90 or 0, 0, 0 end"
        )
        put(
            score,
            {
                "scenes": [
                    dict(good, file="late.lua", seconds=5),
                    dict(good, seconds=1, fade_ms=500),
                    dict(
                        file="green.lua",
                        seconds=seconds - 6,
                        fade_ms=500,
                        transition={"file": "late.shader.lua"},
                    ),
                ]
            },
        )

        with cli.server(*opts):
            status = cli.remote("--target", "fir", "status")
            [approval] = status["approved"]
            assert approval["revision"] == approval["score_sha256"]
            assert approval["map_sha256"] == status["target"]["map_sha256"]
            assert approval["streaming"] is True and approval["prefetch_frames"] == 2 * fps
            assert approval["format"] == "wrgb8" and approval["fps"] == fps
            assert approval["seconds"] == seconds and approval["frames"] == seconds * fps
            assert approval["wire_bytes"] == seconds * fps * count * 4 > 64 << 20
            assert not {"wire_sha256", "motion", "check_loop", "seam_delta"} & approval.keys()

            def fir_metrics():
                suffix = '{target="fir"}'
                return {
                    key.removeprefix("meowlights_").removesuffix(suffix): value
                    for key, value in metrics(cli, revisions=0).items()
                    if key.endswith(suffix)
                }

            assert fir_metrics()["render_errors_total"] == 0
            session = cli.remote(
                "--target",
                "fir",
                "play",
                approval["revision"],
                "--instance",
                status["instance"],
            )["session"]
            red, blue = bytes([0, 60, 0, 0]) * count, bytes([0, 0, 0, 80]) * count
            green = bytes([0, 0, 70, 0]) * count
            wait_for(
                "cut and continued playback",
                lambda: sum(frame == green for _, frame in s.frames) >= fps,
            )
            current = cli.remote("--target", "fir", "status")
            assert current["session"] == session and current["state"] == "playing"
            frames = [frame for _, frame in s.frames]
            cut = frames.index(blue)
            assert s.first == red and frames[0] == red
            assert all(frame == red for frame in frames[:cut])
            second = frames.index(green)
            assert second - cut >= 2 * fps
            assert all(frame == blue for frame in frames[cut:second])
            assert all(frame == green for frame in frames[second:])
            m = fir_metrics()
            assert m["render_errors_total"] == 2 and m["playback_failures_total"] == 0
            assert 0 < m["render_duration_seconds"] < float("inf")
            assert 0 <= m["buffer_fill_ratio"] <= 1
            assert (
                m["buffer_underruns_total"] >= 0 and m["buffer_underruns_total"].is_integer()
            )
            assert "missing_late" in (root / "server.log").read_text()
            assert "late_shader_error" in (root / "server.log").read_text()
            assert cli.remote("--target", "fir", "stop", session)["state"] == "idle"
            assert (s.mode, s.position) == ("playlist", 1)
    print("PASS smoke rejection, long streaming approval and late Lua error cut with metrics")


if __name__ == "__main__":
    exe = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        os.environ["HOME"] = os.environ["USERPROFILE"] = tmp
        for check in (independent, synced, variations, legacy, streaming):
            directory = Path(tmp) / check.__name__
            directory.mkdir()
            os.environ["MEOWLIGHTS_DATA_DIR"] = str(directory / "data")
            check(CLI(exe, directory))
