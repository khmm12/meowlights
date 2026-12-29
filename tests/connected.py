"""Private HTTPS and MCP integration against synthetic loopback endpoints only."""

import asyncio
import base64
import http.client
import json
import os
import socket
import ssl
import subprocess as sp
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from http.server import HTTPServer
from pathlib import Path

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from player import Controller, collect, count, layout
from rig import request

exe = str(Path(sys.argv[1]).resolve())


def cli(*args, bad=False):
    p = sp.run([exe, "--json", *args], capture_output=True, timeout=12)
    assert bool(p.returncode) == bad, (args, p.stderr, p.stdout[:300])
    info = json.loads(p.stdout)
    assert info["ok"] != bad, info
    return info


async def tools(profile, workspace, role, offline):
    params = StdioServerParameters(
        command=exe, args=["mcp", "--profile", str(profile), "--workspace", str(workspace)]
    )
    async with stdio_client(params) as (r, w), ClientSession(r, w) as c:
        await c.initialize()
        names = {t.name for t in (await c.list_tools()).tools}
        assert {
            "list_devices",
            "discover_devices",
            "assign_playlist",
            "get_config",
        }.isdisjoint(names)
        assert ("push_project" in names) == (role != "reader")
        assert ("play_project" in names) == (role == "operator")
        assert ("play_effects" in names) == (role == "operator")
        assert {"list_projects", "pull_project", "player_status"} <= names

        async def call(tool, **kw):
            v = await c.call_tool(tool, kw)
            assert v.content[0].type == "text"
            assert not v.is_error, (tool, v.content[0].text)
            return json.loads(v.content[0].text)

        status = await call("player_status")
        [approval] = status["approved"]
        rev = approval["revision"]
        assert rev in (await call("list_projects"))["revisions"]
        assert (await call("pull_project", revision=rev))["revision"] == rev
        report = await call("preview_playlist", revision=rev, fps=30)
        for key in ("revision", "score_sha256", "map_sha256", "fps", "frames", "wire_bytes"):
            assert report[key] == approval[key] == offline[key]
        assert report["map_sha256"] == status["target"]["map_sha256"]
        assert approval["streaming"] is True and "wire_sha256" not in approval
        assert report["wire_sha256"] == offline["wire_sha256"]
        if role == "author":
            draft = await call(
                "save_effect",
                revision=rev,
                name="new.lua",
                source="return function() return 1,2,3,4 end",
            )
            assert (await call("push_project", revision=draft["revision"]))[
                "revision"
            ] == draft["revision"]
            return draft["revision"]
        if role == "operator":
            started = await call("play_project", revision=rev, instance=status["instance"])
            await asyncio.sleep(0.2)
            current = await call("player_status")
            assert current["state"] == "playing" and current["frames"] > 0, current
            cues = [{"effect": current["playable_effects"][0], "seconds": 1, "seed": 0}]
            result = await call(
                "play_effects",
                instance=status["instance"],
                session=started["session"],
                effects=cues,
            )
            assert result["effects"] == cues
            assert (await call("stop_player", session=started["session"]))["state"] == "idle"
        return rev


def run(root):
    state = root / "server"

    def admin(op, *args, bad=False):
        return cli("server", op, "--state", state, *args, bad=bad)

    def remote(role, op, *args, bad=False):
        return cli("remote", "--profile", root / role, op, *args, bad=bad)

    # A bad endpoint takes precedence over malformed credentials in CLI errors.
    invalid = {
        "endpoint": {"listen": "127.0.0.1:0", "certificate": ""},
        "id": "bad",
        "token": "bad",
    }
    (root / "invalid").write_text(json.dumps(invalid))
    assert "fixed port" in remote("invalid", "status", bad=True)["error"]

    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    for ip in ["224.0.0.1", "255.255.255.255"]:
        admin("init", "--listen", f"{ip}:{port}", bad=True)
    admin("init", "--listen", f"127.0.0.1:{port}", "--tls")
    sample = "examples/winter.meow.json"
    with sp.Popen(
        [
            exe,
            "server",
            "run",
            "--state",
            state,
            "--allow",
            sample,
            "--metrics",
        ],
        stderr=sp.PIPE,
        stdout=sp.PIPE,
        text=True,
    ) as server:
        try:
            assert server.stderr is not None
            line = server.stderr.readline()
            assert line.startswith(("listening http://", "listening https://")), line
            assert admin("health")["ok"]
            # A different (even equally local) issuer must never be accepted.
            other = root / "other"
            cli("server", "init", "--state", other, "--listen", f"127.0.0.1:{port}", "--tls")
            other_cert = json.loads((other / "endpoint.json").read_text())["certificate"]
            invite = root / "race.invite"
            admin("invite", "-o", invite)
            wrong = json.loads(invite.read_text())
            wrong["endpoint"]["certificate"] = other_cert
            (root / "wrong").write_text(json.dumps(wrong))
            cli("pair", root / "wrong", "--profile", root / "wrong-profile", bad=True)

            # A local path error must not consume the one-time invitation.
            cli("pair", invite, "--profile", root / "absent" / "profile", bad=True)
            cli("pair", invite, "--profile", invite, bad=True)
            assert not (state / "grants" / wrong["id"]).exists()

            def race(i):
                return sp.run(
                    [exe, "--json", "pair", invite, "--profile", root / f"pair{i}"],
                    capture_output=True,
                    timeout=10,
                ).returncode

            with ThreadPoolExecutor(4) as pool:
                assert list(pool.map(race, range(4))).count(0) == 1
            blocked = root / "blocked.invite"
            ident = admin("invite", "--out", blocked)["id"]
            admin("revoke", ident)
            cli("pair", blocked, "--profile", root / "denied", bad=True)
            expired = root / "expired.invite"
            ident = admin("invite", "--out", expired)["id"]
            pending = state / "invites" / ident
            pending.write_text(json.dumps({**json.loads(pending.read_text()), "expires": 0}))
            cli("pair", expired, "--profile", root / "expired", bad=True)
            ids = {}
            for role in ["reader", "author", "operator"]:
                invite = root / (role + ".invite")
                ids[role] = admin("invite", "--role", role, "--out", invite)["id"]
                paired = cli("pair", invite, "--profile", root / role)
                assert paired["role"] == role and paired["id"] == ids[role]
                cli("pair", invite, "--profile", root / "reused", bad=True)
                assert remote(role, "status")["role"] == role
                if os.name == "posix":
                    assert (root / role).stat().st_mode & 0o077 == 0
            geometry = root / "geometry.json"
            geometry.write_bytes(request(root / "reader", "geometry"))
            offline = cli("project", sample, "--map", geometry)
            rev = offline["revision"]
            instance = remote("operator", "status")["instance"]
            remote("operator", "play", rev, "--instance", "stale", bad=True)
            remote("reader", "push", sample, bad=True)
            remote("author", "play", rev, "--instance", instance, bad=True)
            # Permission to play must never grant access to the source code.
            assert remote("reader", "list")["revisions"] == []
            remote("reader", "pull", rev, "-o", root / "check.json", bad=True)
            assert not (root / "check.json").exists()
            assert remote("author", "push", sample)["revision"] == rev
            remote("reader", "pull", rev, "-o", root / "check.json")
            assert cli("project", root / "check.json")["revision"] == rev
            draft = asyncio.run(tools(root / "author", root / "a", "author", offline))
            assert draft in remote("reader", "list")["revisions"]
            remote("operator", "play", draft, "--instance", instance, bad=True)
            assert remote("operator", "status")["state"] == "idle"
            asyncio.run(tools(root / "reader", root / "r", "reader", offline))
            asyncio.run(tools(root / "operator", root / "o", "operator", offline))
            session = remote("operator", "play", rev, "--instance", instance)["session"]
            time.sleep(0.15)
            remote("operator", "play", rev, "--instance", instance, bad=True)
            remote("operator", "stop", "stale", bad=True)
            assert remote("operator", "status")["state"] == "playing"

            def metrics():
                ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
                cert = json.loads((root / "reader").read_bytes())["endpoint"]["certificate"]
                ctx.load_verify_locations(cadata=base64.b64decode(cert))
                c = http.client.HTTPSConnection("127.0.0.1", port, context=ctx, timeout=5)
                c.request("GET", "/metrics")
                res = c.getresponse()
                assert res.status == 200 and res.getheader("Content-Type").startswith(
                    "text/plain"
                )
                data = res.read().decode()
                c.close()
                assert not any(
                    key in data
                    for key in [session, instance, rev, ids["operator"], "lua", "token"]
                )
                return dict(
                    line.split() for line in data.splitlines() if not line.startswith("#")
                )

            m = metrics()
            assert m["meowlights_live"] == "0"
            assert int(m["meowlights_frames_total"]) > 0 and m["meowlights_playing"] == "1"
            assert (
                m["meowlights_approved"] == "1" and m["meowlights_library_revisions"] == "2"
            )
            remote("operator", "stop", session)
            n = metrics()
            assert n["meowlights_playing"] == "0" and int(
                n["meowlights_frames_total"]
            ) >= int(m["meowlights_frames_total"])
            invite = root / "temporary.invite"
            grant = admin("invite", "--role", "operator", "--out", invite)["id"]
            cli("pair", invite, "--profile", root / "temporary")
            remote("temporary", "play", rev, "--instance", instance)
            admin("revoke", ids["author"])
            remote("author", "status", bad=True)
            time.sleep(0.4)
            assert remote("reader", "status")["state"] == "playing"
            admin("revoke", grant)
            remote("temporary", "status", bad=True)
            until = time.monotonic() + 3
            while time.monotonic() < until and remote("reader", "status")["state"] != "idle":
                time.sleep(0.05)
            assert remote("operator", "status")["state"] == "idle"
        finally:
            server.terminate()
            server.wait(timeout=10)
        if os.name == "posix":
            assert server.returncode == 0, server.stderr.read()
        print(
            "PASS private HTTPS: pairing, least privilege, preview parity, immutable library, approved playback, stale sessions and revocation"
        )

    # Restart the same private server with only a loopback controller. Its
    # approved input snapshot must not follow edits to a file after launch.
    project = root / "approved.json"
    project.write_bytes(Path(sample).read_bytes())
    capture = root / "saved.json"
    capture.write_text(json.dumps({**layout, "unrelated": "private-test-data"}))
    with (
        HTTPServer(("127.0.0.1", 0), Controller) as controller,
        socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp,
    ):
        udp.bind(("127.0.0.1", 0))
        controller.case = "connected"
        controller.frames, controller.writes, controller.errors = [], [], []
        controller.done = threading.Event()
        controller.first = None
        controller.position = 1
        controller.mode = "playlist"
        controller.sessions = controller.maps = 0
        http_thread = threading.Thread(
            target=controller.serve_forever, args=(0.03,), daemon=True
        )
        reader = threading.Thread(target=collect, args=(udp, controller), daemon=True)
        http_thread.start()
        reader.start()
        pin = root / "fixture.json"
        pin.write_text(
            json.dumps(
                dict(
                    ip="127.0.0.1",
                    uid="fixture",
                    code="TEST",
                    fw="test",
                    count=count,
                    playlist="list",
                    http_port=controller.server_port,
                    udp_port=udp.getsockname()[1],
                )
            )
        )
        with sp.Popen(
            [
                exe,
                "server",
                "run",
                "--state",
                state,
                "--allow",
                project,
                "--map",
                capture,
                "--device",
                pin,
            ],
            stderr=sp.PIPE,
            stdout=sp.PIPE,
            text=True,
        ) as server:
            try:
                assert server.stderr is not None
                line = server.stderr.readline()
                assert line.startswith(("listening http://", "listening https://")), line
                profile = json.loads((root / "reader").read_bytes())
                ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
                ctx.load_verify_locations(
                    cadata=base64.b64decode(profile["endpoint"]["certificate"])
                )
                conn = http.client.HTTPSConnection("127.0.0.1", port, context=ctx, timeout=5)
                conn.request("GET", "/metrics")
                assert conn.getresponse().status == 404
                conn.close()
                # Authentication precedes body reads. A rejected request may
                # close the socket before a second POST can reuse it.
                conn.request("POST", "/v1/geometry")
                res = conn.getresponse()
                assert res.status == 401
                res.read()
                conn.close()
                auth = "Bearer " + profile["id"] + "." + profile["token"]
                conn.request("POST", "/v1/geometry", b"{}", headers={"Authorization": auth})
                res = conn.getresponse()
                assert res.status == 200
                data = res.read()
                assert (
                    b"private-test-data" not in data
                    and len(json.loads(data)["coordinates"]) == count
                )
                conn.close()
                remote("author", "status", bad=True)
                remote("operator", "play", rev, "--instance", instance, bad=True)
                status = remote("operator", "status")
                assert (
                    status["live"]
                    and status["instance"] != instance
                    and controller.sessions == 0
                )
                project.write_text("invalid after approval")
                active = remote("operator", "play", rev, "--instance", status["instance"])
                until = time.monotonic() + 3
                while len(controller.frames) < 3 and time.monotonic() < until:
                    time.sleep(0.03)
                assert controller.first and controller.frames and not controller.errors
                assert controller.first == controller.frames[0][1] and controller.mode == "rt"
                # Slow library uploads must not starve status or stop.
                stalled = []
                try:
                    op = json.loads((root / "operator").read_bytes())
                    for _ in range(4):
                        slow = http.client.HTTPSConnection(
                            "127.0.0.1", port, context=ctx, timeout=5
                        )
                        stalled.append(slow)
                        slow.putrequest("POST", "/v1/push")
                        slow.putheader(
                            "Authorization", "Bearer " + op["id"] + "." + op["token"]
                        )
                        slow.putheader("Content-Length", "5000")
                        slow.endheaders()
                    time.sleep(0.15)
                    assert remote("reader", "status")["state"] == "playing"
                    assert remote("operator", "stop", active["session"])["state"] == "idle"
                finally:
                    for slow in stalled:
                        slow.close()
                assert controller.mode == "playlist" and controller.position == 1
                controller.case = "override"
                controller.frames.clear()
                controller.first = None
                remote("operator", "play", rev, "--instance", status["instance"])
                until = time.monotonic() + 4
                while (
                    time.monotonic() < until
                    and remote("reader", "status")["state"] != "failed"
                ):
                    time.sleep(0.08)
                assert (
                    controller.mode == "off"
                    and remote("reader", "status")["state"] == "failed"
                )
                if os.name == "posix":
                    # Resume explicitly, then SIGTERM during playback.
                    controller.mode, controller.case = "playlist", "connected"
                    controller.frames.clear()
                    controller.first = None
                    remote("operator", "play", rev, "--instance", status["instance"])
                    until = time.monotonic() + 3
                    while len(controller.frames) < 3 and time.monotonic() < until:
                        time.sleep(0.03)
                    assert controller.frames and controller.mode == "rt"
            finally:
                server.terminate()
                server.wait(timeout=10)
                controller.shutdown()
                controller.done.set()
                reader.join()
                http_thread.join()
            assert not controller.errors
            if os.name == "posix":
                assert server.returncode == 0, server.stderr.read()
                assert controller.mode == "playlist" and controller.position == 1
            print(
                "PASS restart, pinned geometry, loopback UDP, immutable approval, restoration and manual override"
            )


with tempfile.TemporaryDirectory() as tmp:
    os.environ["HOME"] = os.environ["USERPROFILE"] = tmp
    run(Path(tmp))
