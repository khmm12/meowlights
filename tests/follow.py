"""Exercise trusted shows and playlist following against a loopback controller."""

import argparse
import base64
import hashlib
import http.client
import json
import os
import re
import socket
import ssl
import subprocess as sp
import tempfile
import threading
import time
from contextlib import closing, contextmanager
from http.server import HTTPServer
from pathlib import Path

from player import Controller, collect, count, layout

LOOPBACK = "127.0.0.1"
FPS = "30"
STABLE = 3.0


def put(path, data):
    path.write_text(json.dumps(data))
    return path


def wait_for(description, check, timeout=9):
    deadline = time.monotonic() + timeout
    while True:
        result = check()
        if result:
            return result
        assert time.monotonic() < deadline, f"timed out waiting for {description}"
        time.sleep(0.06)


class WatchController(Controller):
    def handle_request(self):
        s = self.server
        assert isinstance(s, WatchServer)
        path = self.path.removeprefix("/xled/v1/")
        if self.command == "GET" and (path == "playlist" or path.startswith("playlist/")):
            s.playlist_reads.append(path)
        if self.command == "POST" and path == "led/rt/frame" and s.first is None:
            s.udp_before_bootstrap = bool(s.frames)
        super().handle_request()

    do_GET = do_POST = handle_request

    def read_mode(self, s):
        if s.case == "offline_preflight" and s.maps >= 2:
            return self.reply(503)
        # Reject the last preflight check and the first poll after renewal.
        if s.case == "expired_preflight" and s.maps == 2 and s.sessions <= 2:
            return self.reply(401)
        mode = s.mode
        if s.case == "bootstrap_override" and mode == "rt" and s.mode_reads[-1:] == ["rt"]:
            s.mode = mode = "movie"
        if mode == "rt" and s.frames and s.rt_faults:
            fault = s.rt_faults.pop(0)
            if isinstance(fault, float):
                # Hold the single-threaded controller past a GET's deadline.
                time.sleep(fault)
                self.close_connection = True
                return
            if fault == "override":
                s.mode = "movie"
                return self.reply(503)
            return self.reply(fault)
        if mode == "playlist" and s.mode_reads[-1:] == ["off"] and s.faults:
            code = s.faults.pop(0)
            if code == 401:
                # Another client selects playlist and invalidates our session.
                s.header = "other-client"
            return self.reply(code)
        if mode == "playlist" and s.mode_reads[-1:] == ["off"]:
            s.playlist_at = time.monotonic()
        s.mode_reads.append(mode)
        return self.reply(mode=mode)


class WatchServer(HTTPServer):
    def __init__(self, case, uid, capture, host=LOOPBACK):
        assert host in (LOOPBACK, "127.0.0.2")
        super().__init__((host, 0), WatchController)
        self.case = case
        self.uid, self.layout = uid, capture
        self.contacts = 0
        self.writes: list[str] = []
        self.frames: list[tuple[int, bytes]] = []
        self.playlist_reads: list[str] = []
        self.udp_before_bootstrap = False
        self.errors: list[str] = []
        self.mode_reads: list[str] = []
        self.faults: list[int] = []
        self.rt_faults: list[int | float | str] = []
        self.mode, self.position = "playlist", 1
        self.sessions = self.maps = 0
        self.first: bytes | None = None
        self.done = threading.Event()

    def get_request(self):
        request = super().get_request()
        self.contacts += 1  # Even a pre-login identity check counts as contact.
        return request


@contextmanager
def controller(root, case, *, uid="fixture", capture=layout, host=LOOPBACK):
    with (
        WatchServer(case, uid, capture, host) as s,
        socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp,
    ):
        udp.bind((host, 0))
        pin = put(
            root / "pin.json",
            dict(
                ip=host,
                uid=uid,
                code="TEST",
                fw="test",
                count=count,
                playlist="list",
                http_port=s.server_port,
                udp_port=udp.getsockname()[1],
            ),
        )
        http = threading.Thread(target=s.serve_forever, args=(0.03,), daemon=True)
        reader = threading.Thread(target=collect, args=(udp, s), daemon=True)
        http.start()
        reader.start()
        try:
            yield s, pin
        finally:
            s.shutdown()
            s.done.set()
            reader.join(2)
            http.join(2)
        assert not reader.is_alive() and not http.is_alive()
        assert not s.errors, s.errors


class CLI:
    def __init__(self, exe, root):
        self.exe = exe
        self.root = root
        self.state = root / "state"
        self.profile = root / "operator.json"

    def run(self, *args, bad=False):
        proc = sp.run([self.exe, "--json", *args], capture_output=True, text=True, timeout=12)
        assert (proc.returncode != 0) == bad, (args, proc.stdout, proc.stderr)
        if not bad:
            report = json.loads(proc.stdout)
            assert report["ok"], (args, report)
            return report

    def admin(self, command, *args, **kw):
        return self.run("server", command, "--state", self.state, *args, **kw)

    def remote(self, *args, **kw):
        return self.run("remote", "--profile", self.profile, *args, **kw)

    def init(self):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            sock.bind((LOOPBACK, 0))
            port = sock.getsockname()[1]
        self.admin("init", "--listen", f"{LOOPBACK}:{port}", "--tls")

    @contextmanager
    def server(self, *args, failed_release=False, pair=True):
        cmd = [self.exe, "server", "run", "--state", self.state, *args]
        log = self.root / "server.log"
        with log.open("wb") as stream, sp.Popen(cmd, stdout=stream, stderr=stream) as proc:

            def listening():
                assert proc.poll() is None, log.read_text(errors="replace")
                data = log.read_bytes()
                return b"listening http://" in data or b"listening https://" in data

            try:
                wait_for("server listener", listening)
                if pair:
                    invite = self.root / "operator.invite"
                    self.admin("invite", "--role", "operator", "-o", invite)
                    self.run("pair", invite, "--profile", self.profile)
                yield
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=10)
                    except sp.TimeoutExpired:
                        proc.kill()
                        proc.wait()
                        raise AssertionError(log.read_text(errors="replace")) from None
            if os.name == "posix" and failed_release:
                assert (
                    proc.returncode > 0 and b"could not confirm release" in log.read_bytes()
                )
            elif os.name == "posix":
                assert proc.returncode == 0, log.read_text(errors="replace")


def recorded_show(cli, capture):
    digest = cli.run("inspect", "--map", capture)["layout"]
    assert re.fullmatch(r"[0-9a-f]{64}", digest), digest
    reversed_map = put(
        cli.root / "reordered.json", {**layout, "coordinates": layout["coordinates"][::-1]}
    )
    assert cli.run("inspect", "--map", reversed_map)["layout"] != digest
    recording = cli.root / "sample.wrgb"
    wire = bytes([3, 20, 40, 60]) * count + bytes([5, 22, 44, 66]) * count
    recording.write_bytes(wire)
    score = put(
        cli.root / "recorded.json",
        {"scenes": [{"file": recording.name, "seconds": 1, "fps": 2, "layout": digest}]},
    )
    original = {p: p.read_bytes() for p in (score, recording)}
    out = cli.root / "export"
    report = cli.run("show", score, "--map", capture, "--fps", "2", "--export", out)
    assert report["frames"] == 2 and report["wire_sha256"] == hashlib.sha256(wire).hexdigest()
    assert (out / "movie.wrgb").read_bytes() == wire
    interpolated = cli.root / "interpolated"
    cli.run("show", score, "--map", capture, "--fps", "4", "--export", interpolated)
    stride = 4 * count
    midpoint = bytes([4, 21, 42, 63]) * count
    assert (interpolated / "movie.wrgb").read_bytes() == (
        wire[:stride] + midpoint + wire[stride:] + midpoint
    )
    cli.run("show", score, "--map", reversed_map, "--fps", "2", bad=True)
    assert all(p.read_bytes() == raw for p, raw in original.items())
    print(
        "PASS recorded show: inspect layout binding, exact WRGB, interpolation and remap rejection"
    )
    return score


def command_args(score, capture, pin):
    return (
        "--allow-show",
        score,
        "--map",
        capture,
        "--device",
        pin,
        "--follow-playlist",
        "--fps",
        FPS,
    )


def invalid_flags(cli, s, score, other_score, capture, pin):
    portable = Path(__file__).resolve().parents[1] / "examples/winter.meow.json"
    follow = ("--follow-playlist", "--fps", FPS)
    show = ("--allow-show", score)
    saved_map = ("--map", capture)
    device = ("--device", pin)
    for args in (
        (*show, *saved_map),
        (*show, *device),
        (*saved_map, *device),
        (*show, *saved_map, *device, "--allow-show", other_score),
        (*show, *saved_map, *device, "--allow", portable),
    ):
        cli.admin("run", *follow, *args, bad=True)
    cli.admin("run", "--allow", score, *saved_map, bad=True)
    assert not (s.sessions or s.mode_reads or s.writes or s.frames), (
        "invalid CLI touched controller"
    )
    print("PASS CLI rejects incomplete, mixed and multiple follow approvals")


def status_at(cli, mode, state):
    report = cli.remote("status")
    assert report["following"] is True and report["live"] is True, report
    return (
        report if (report.get("controller_mode"), report["state"]) == (mode, state) else None
    )


def observe(s, mode):
    start = len(s.mode_reads)
    changed_at = time.monotonic()
    s.mode = mode  # An external operator; this deliberately bypasses HTTP and UDP.
    wait_for(f"controller read of {mode}", lambda: mode in s.mode_reads[start:])
    return changed_at


def until_idle(cli, mode):
    return wait_for(f"idle in {mode}", lambda: status_at(cli, mode, "idle"))


def quiet(s, baseline=(0, 0), *, seconds=0):
    time.sleep(seconds)
    assert (len(s.writes), len(s.frames)) == baseline and not s.errors, (
        s.mode,
        s.writes,
        len(s.frames),
        s.errors,
    )


def start_playing(cli, s, revision, baseline=(0, 0), *, changed_at, earlier=None):
    # The worker may poll at any cadence, but must never take over before 3 s
    # of uninterrupted playlist. Allow 100 ms of sampling margin in this test.
    quiet(s, baseline, seconds=max(0, changed_at + STABLE - 0.1 - time.monotonic()))
    active = wait_for("following in RT", lambda: status_at(cli, "rt", "playing"))
    assert active["revision"] == revision and active["session"] and active["frames"] > 0, (
        active
    )
    assert active["session"] != earlier, active
    wait_for("UDP frames", lambda: len(s.frames) >= baseline[1] + 3)

    def advanced():
        report = status_at(cli, "rt", "playing")
        return (
            report
            and report["session"] == active["session"]
            and report["frames"] > active["frames"]
        )

    wait_for("increasing frame counter", advanced)
    expected = bytes([204, 17, 33, 99]) * count
    assert s.first == expected and not s.errors
    assert all(frame == expected for _, frame in s.frames[baseline[1] :])
    return active["session"]


def follow_lifecycle(cli, s, cmd, report):
    with cli.server(*cmd):
        idle = until_idle(cli, "playlist")
        [approved] = idle["approved"]
        revision = report["score_sha256"]
        assert approved["revision"] == approved["score_sha256"] == revision, approved
        assert approved["map_sha256"] == idle["target"]["map_sha256"]
        for key in ("fps", "frames", "wire_bytes"):
            assert approved[key] == report[key], approved
        wire = bytes([204, 17, 33, 99]) * count * report["frames"]
        assert report["wire_sha256"] == hashlib.sha256(wire).hexdigest()
        assert cli.remote("list")["revisions"] == []
        pulled = cli.root / "unpublished.json"
        cli.remote("pull", revision, "-o", pulled, bad=True)
        assert not pulled.exists()
        cli.remote("play", revision, "--instance", idle["instance"], bad=True)
        quiet(s, seconds=STABLE + 0.25)
        print("PASS no takeover at startup in playlist; local score not published")

        observe(s, "off")
        observe(s, "movie")
        observe(s, "playlist")
        quiet(s, seconds=0.25)
        observe(s, "movie")  # The first playlist observation must not count toward takeover.
        quiet(s)
        session = start_playing(cli, s, revision, changed_at=observe(s, "playlist"))
        logins, reads = s.sessions, len(s.mode_reads)
        wait_for("two RT mode checks", lambda: s.mode_reads[reads:].count("rt") >= 2)
        assert s.sessions == logins, "controller was reauthenticated while polling RT"
        print(
            "PASS observed OFF and stable playlist required; UDP and frame counters verified"
        )

        # Physical takeover must yield without trying to restore the previous playlist.
        writes = len(s.writes)
        observe(s, "movie")
        until_idle(cli, "movie")
        observe(s, "playlist")
        baseline = (writes, len(s.frames))
        quiet(s, baseline, seconds=STABLE + 0.25)
        assert s.mode == "playlist"

        observe(s, "off")
        session = start_playing(
            cli, s, revision, baseline, changed_at=observe(s, "playlist"), earlier=session
        )
        writes = len(s.writes)
        observe(s, "off")
        until_idle(cli, "off")
        observe(s, "off")  # The waiting follower must also sample OFF.
        baseline = (writes, len(s.frames))
        quiet(s, baseline)
        assert s.mode == "off"
        print("PASS manual override and OFF yield without control writes")

        session = start_playing(
            cli, s, revision, baseline, changed_at=observe(s, "playlist"), earlier=session
        )
        cli.remote("stop", "stale", bad=True)
        still_playing = status_at(cli, "rt", "playing")
        assert still_playing and still_playing["session"] == session
        cli.remote("stop", session)
        until_idle(cli, "playlist")
        assert s.position == 1
        baseline = (len(s.writes), len(s.frames))
        quiet(s, baseline, seconds=STABLE + 0.25)
        print("PASS exact-session stop restores fallback and waits for a new OFF edge")

        observe(s, "off")
        start_playing(
            cli, s, revision, baseline, changed_at=observe(s, "playlist"), earlier=session
        )
        assert s.mode == "rt"
    if os.name == "posix":
        assert (s.mode, s.position) == ("playlist", 1), (s.mode, s.position, s.writes)
        assert s.writes[-2:] == ["led/mode", "playlist/current"], s.writes
        print("PASS graceful shutdown restores original playlist selection when owned")


def remapped_controller(cli, s, cmd):
    with cli.server(*cmd):
        until_idle(cli, "playlist")
        before = s.maps
        observe(s, "off")
        observe(s, "playlist")
        wait_for("ordered layout verification", lambda: s.maps >= max(2, before + 1))
        quiet(s, seconds=STABLE + 0.25)
        assert s.mode == "playlist" and s.position == 1
    quiet(s)
    print("PASS controller remap blocks takeover without writes or UDP")


def interrupted_power_on(cli, s, cmd):
    with cli.server(*cmd):
        [approved] = until_idle(cli, "playlist")["approved"]
        observe(s, "off")
        s.faults = {"power_on": [401], "repeat_expiry": [401, 401], "unavailable": [503]}[
            s.case
        ]
        observe(s, "playlist")
        assert not s.faults
        if s.case == "power_on":
            start_playing(cli, s, approved["revision"], changed_at=s.playlist_at)
            assert s.sessions == 2 and s.writes == ["led/mode", "led/rt/frame"]
            assert all(token == 2 for token, _ in s.frames)
            observe(s, "movie")
            until_idle(cli, "movie")
            assert s.writes == ["led/mode", "led/rt/frame"]
            print(
                "PASS power-on token rotation: stable playlist, renewed UDP, manual override"
            )
        else:
            quiet(s, seconds=STABLE + 0.75)
            until_idle(cli, "playlist")
            assert not s.maps
            warning = "session expired" if s.case == "repeat_expiry" else "HTTP 503"
            assert warning in (cli.root / "server.log").read_text()
            print(f"PASS {s.case} discards the power-on edge")


def bootstrap_override(cli, s, cmd):
    with cli.server(*cmd):
        until_idle(cli, "playlist")
        observe(s, "off")
        observe(s, "playlist")
        until_idle(cli, "movie")
        assert s.first is None and not s.frames and s.writes == ["led/mode"]
    print("PASS manual override while sampling forbids bootstrap and restoration")


def expired_preflight(cli, s, cmd):
    with cli.server(*cmd):
        until_idle(cli, "playlist")
        observe(s, "off")
        observe(s, "playlist")
        wait_for("recovery after rejected renewal", lambda: s.sessions == 3)
        assert (
            "waiting for controller: session expired" in (cli.root / "server.log").read_text()
        )
        quiet(s, seconds=STABLE + 0.25)
        until_idle(cli, "playlist")
    print("PASS preflight session expiry consumes the edge without taking over")


def metrics(cli):
    endpoint = json.loads(cli.profile.read_bytes())["endpoint"]
    host, port = endpoint["listen"].split(":")
    assert host == LOOPBACK
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.load_verify_locations(cadata=base64.b64decode(endpoint["certificate"]))
    conn = http.client.HTTPSConnection(host, int(port), context=ctx, timeout=5)
    with closing(conn):
        conn.request("GET", "/metrics")
        response = conn.getresponse()
        assert response.status == 200, response.status
        return response.read().splitlines()


def monitor_recovery(cli, s, cmd):
    with cli.server(*cmd, "--metrics"):
        [approved] = until_idle(cli, "playlist")["approved"]
        initial = metrics(cli)
        s.header = "other-client"
        wait_for("idle reauthentication", lambda: s.sessions == 2)
        until_idle(cli, "playlist")
        observe(s, "off")
        session = start_playing(
            cli, s, approved["revision"], changed_at=observe(s, "playlist")
        )
        s.header = "other-client"
        wait_for("new UDP token", lambda: s.frames[-1][0] == 3)
        for fault in (503, 2.0):
            start = len(s.mode_reads)
            s.rt_faults = [fault]
            wait_for("injected mode error", lambda: not s.rt_faults)
            wait_for(
                "monitor recovery",
                lambda start=start: len(s.mode_reads) >= start + 3 or len(s.writes) > 2,
            )
            assert s.writes == ["led/mode", "led/rt/frame"], s.writes
            assert cli.remote("status")["session"] == session
        assert b"meowlights_reauthentications_total 0" in initial
        assert b"meowlights_reauthentications_total 2" in metrics(cli)
        assert s.sessions == 3
        s.rt_faults = ["override"]
        until_idle(cli, "movie")
        assert s.writes == ["led/mode", "led/rt/frame"]
        assert b"meowlights_playback_failures_total 0" in metrics(cli)
        assert "session expired" not in (cli.root / "server.log").read_text()
        print("PASS verified renewals, RT timeout and 503 recovery, override during retry")

        observe(s, "off")
        start_playing(
            cli,
            s,
            approved["revision"],
            (len(s.writes), len(s.frames)),
            changed_at=observe(s, "playlist"),
        )
        s.rt_faults = [503, 503]
        until_idle(cli, "playlist")
        assert not s.rt_faults and s.position == 1
        assert s.writes[-2:] == ["led/mode", "playlist/current"]
        assert b"meowlights_playback_failures_total 1" in metrics(cli)
        print("PASS repeated RT read failure ends playback and restores the fallback")


def reject_restore(cli, s, cmd):
    with cli.server(*cmd, "--metrics", failed_release=True):
        [approved] = until_idle(cli, "playlist")["approved"]
        observe(s, "off")
        session = start_playing(
            cli, s, approved["revision"], changed_at=observe(s, "playlist")
        )
        cli.remote("stop", session)
        wait_for("rejected selection", lambda: "playlist/current" in s.writes)
        reads = len(s.mode_reads)
        wait_for(
            "subsequent playlist polls", lambda: s.mode_reads[reads:].count("playlist") >= 2
        )
        assert status_at(cli, "playlist", "failed"), cli.remote("status")
        assert b"meowlights_failed 1" in metrics(cli)
        assert s.position == 0 and s.writes.count("playlist/current") == 1
    print("PASS failed restoration stays visible through later polls and shutdown")


def run(exe, root):
    capture = put(root / "map.json", layout)
    effect = root / "glow.lua"
    effect.write_text("return function() return 17,33,99,204 end")
    score = put(root / "glow.json", {"scenes": [{"file": effect.name, "seconds": 1}]})
    cli = CLI(exe, root)
    recorded = recorded_show(cli, capture)
    original = {p: p.read_bytes() for p in (score, effect, capture, recorded)}
    report = cli.run("show", score, "--map", capture, "--fps", FPS)
    cli.init()
    with controller(root, "follow") as (s, pin):
        invalid_flags(cli, s, score, recorded, capture, pin)
        follow_lifecycle(cli, s, command_args(score, capture, pin), report)
    for case, check in (
        ("power_on", interrupted_power_on),
        ("repeat_expiry", interrupted_power_on),
        ("unavailable", interrupted_power_on),
        ("remap", remapped_controller),
        ("monitor_recovery", monitor_recovery),
        ("reject_restore", reject_restore),
        ("bootstrap_override", bootstrap_override),
        ("expired_preflight", expired_preflight),
    ):
        folder = root / case
        folder.mkdir()
        fixture = CLI(exe, folder)
        fixture.init()
        with controller(folder, case) as (s, pin):
            check(fixture, s, command_args(score, capture, pin))
    assert all(p.read_bytes() == raw for p, raw in original.items()), "trusted inputs changed"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    exe = parser.parse_args().exe.resolve()
    with tempfile.TemporaryDirectory() as tmp:
        os.environ["HOME"] = os.environ["USERPROFILE"] = tmp
        run(exe, Path(tmp))
