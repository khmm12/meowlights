"""Exercise the real CLI against a disposable loopback HTTP controller."""

import base64
import copy
import hashlib
import json
import os
import socket
import subprocess as sp
import sys
import tempfile
import threading
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from uuid import uuid4

exe = Path(sys.argv[1]).resolve()
uid = f"TEST-{uuid4()}"
# A fictional controller: compatibility must not depend on known retail models.
MODEL, FIRMWARE, LEDS = "TEST-RGBW", "9.8.7", 240
layout = {
    "source": "2d",
    "synthesized": False,
    "coordinates": [{"x": i % 20, "y": i // 20} for i in range(LEDS)],
}
original = {
    "name": "Keep",
    "unique_id": "KEEP",
    "id": 5,
    "frames_number": 8,
    "fps": 4,
    "descriptor_type": "rgbw_raw",
    "leds_per_frame": LEDS,
}
playlist = {
    "name": "Original",
    "unique_id": "LIST",
    "fade_mode": "dip",
    "fade_in_ms": 500,
    "fade_out_ms": 500,
    "entries": [{"unique_id": "KEEP", "duration": 12}],
}


class Controller(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, status=200, **fields):
        body = json.dumps({"code": 1000, **fields}).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def disconnect(self):
        self.connection.shutdown(socket.SHUT_RDWR)
        self.connection.close()

    def do_GET(self):
        s = self.server
        path = self.path.removeprefix("/xled/v1/")
        if path == "gestalt":
            return self.reply(**s.gestalt)
        if self.headers.get("X-Auth-Token") != s.token:
            return self.reply(401)
        if path == "movies":
            s.reads += 1
            return self.reply(**s.inv)
        if path == "playlist":
            return self.reply(**s.pl)
        if path == "led/mode":
            return self.reply(mode=s.mode)
        if path == "led/layout/full":
            return self.reply(**s.layout)
        if path == "fw/version":
            return self.reply(version=s.firmware)
        return self.reply(404)

    def do_POST(self):
        s = self.server
        path = self.path.removeprefix("/xled/v1/")
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if path == "login":
            s.logins += 1
            return self.reply(authentication_token=s.token, **{"challenge-response": "echo"})
        if self.headers.get("X-Auth-Token") != s.token:
            return self.reply(401)
        if path == "verify":
            return self.reply()
        s.writes.append(path)
        if path == "movies/new":
            s.pending = {"id": len(s.payloads), **json.loads(body)}
            if s.case == "lost_alloc":
                return self.disconnect()
            if s.case == "collision":
                return self.reply(id=5)
            if s.case == "rejected":
                return self.reply(code=1101)
            return self.reply(id=s.pending["id"])
        if path == "movies/full":
            assert self.headers["Content-Type"] == "application/octet-stream"
            s.payloads.append(body)
            s.inv["movies"].append(s.pending)
            s.inv["available_frames"] -= s.pending["frames_number"] + (
                6 if s.case == "overhead" else 3
            )
            if s.case == "lost_full":
                return self.disconnect()
            if s.case == "corrupt":
                s.inv["movies"][0]["name"] = "changed"
            if s.case == "override":
                s.mode = "off"
            return self.reply()
        if path == "playlist":
            s.pl = json.loads(body)
            if s.case == "lost_list":
                return self.disconnect()
            if s.case == "wrong_list":
                s.pl["entries"].reverse()
            return self.reply()
        return self.reply(404)

    def do_DELETE(self):
        self.server.writes.append("DELETE")
        self.reply(405)


def run(*args, ok=True, env=None):
    p = sp.run([exe, "--json", *args], capture_output=True, timeout=15, env=env)
    r = json.loads(p.stdout)
    assert r["ok"] == ok == (p.returncode == 0), (args, r, p.stderr)
    return r


def exercise(s, d, case, lock):
    s.case = case
    s.logins = 0
    s.firmware = FIRMWARE
    s.gestalt = dict(
        uuid=uid,
        product_code=MODEL,
        number_of_led=LEDS,
        led_profile="RGBW",
        bytes_per_led=4,
        max_movies=5,
    )
    if case == "rgb":
        s.gestalt.update(led_profile="RGB", bytes_per_led=3)
    if case == "no_storage":
        del s.gestalt["max_movies"]
    if case == "single_movie":
        s.gestalt["max_movies"] = 1
    s.layout = layout
    s.payloads = []
    s.reads = 0
    s.mode = "playlist"
    s.writes = []
    s.pl = copy.deepcopy(playlist)
    s.inv = {
        "max": 5,
        "available_frames": 28,
        "max_capacity": 200,
        "movies": [original.copy()],
    }
    recipe = {
        "uploads": [{"name": name, "folder": name} for name in ["amber", "jade"]],
        "playlist": [
            {"upload": "jade", "duration": 3},
            {"existing": "KEEP", "duration": 12},
            {"upload": "amber", "duration": 4},
            {"upload": "jade", "duration": 6},
        ],
    }
    if case == "space":
        s.inv["available_frames"] = 27
    if case == "slots":
        s.inv["max"] = 2
    if case == "off":
        s.mode = "off"
    if case == "list_only":
        recipe = {"playlist": [{"existing": "KEEP", "duration": 22}]}
    if case == "append_only":
        del recipe["playlist"]
    recipe_path = d / "recipe.json"
    recipe_path.write_text(json.dumps(recipe))
    before = copy.deepcopy(s.inv)
    backup = d / (case + ".json")
    args = [recipe_path, "--map", d / "map.json", "--device", d / "device.json"]
    if case == "legacy_locked":
        import fcntl

        legacy = d / ".meowlights" / lock.name
        legacy.parent.mkdir()
        with legacy.open("wb") as guard:
            fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = run("library", "plan", *args, ok=False)
            assert "busy" in result["error"] and s.reads == 0 and not s.writes
        return
    if case in ("off", "rgb", "no_storage", "single_movie"):
        result = run("library", "plan", *args, ok=False)
        if case != "off":
            assert s.logins == 0
        if case == "no_storage":
            assert "max_movies" in result["error"]
        assert not s.writes
        return
    plan = run("library", "plan", *args)
    assert s.writes == []
    if case in ("space", "slots"):
        assert not plan["budget"]["fits"] and "approval" not in plan
        run(
            "library",
            "apply",
            *args,
            "--confirm",
            "0" * 64,
            "--backup",
            backup,
            "--replace-playlist",
            ok=False,
        )
        assert not s.writes
        return
    if case == "stale":
        s.inv["available_frames"] += 1
    if case == "changed_uid":
        s.gestalt["uuid"] = "OTHER"
    if case == "changed_model":
        s.gestalt["product_code"] = "OTHER"
    if case == "changed_fw":
        s.firmware = "changed"
    if case == "changed_list":
        s.pl["entries"][0]["duration"] += 1
    if case == "changed_recipe":
        recipe["playlist"][0]["duration"] += 1
        recipe_path.write_text(json.dumps(recipe))
    if case == "remap":
        s.layout = {**layout, "coordinates": layout["coordinates"][::-1]}
    cmd = ["library", "apply", *args, "--confirm", plan["approval"], "--backup", backup]
    if case not in ("no_consent", "append_only"):
        cmd.append("--replace-playlist")
    if case == "superseded":
        fresh = run("library", "plan", *args)
        assert fresh["approval"] != plan["approval"]
    if case == "expired":
        data = json.loads(lock.read_bytes())
        data["created"] = 1
        lock.write_text(json.dumps(data))
    if case == "locked":
        import fcntl

        other = d / "other.json"
        other.write_bytes((d / "device.json").read_bytes())
        cmd[cmd.index("--device") + 1] = other
        runtime = d / "runtime"
        runtime.mkdir(mode=0o700, exist_ok=True)
        env = {
            **os.environ,
            "XDG_RUNTIME_DIR": str(runtime),
            "XDG_STATE_HOME": str(d / "alt-state"),
        }
        with lock.open("rb") as guard:
            fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = run(*cmd, ok=False, env=env)
            assert "busy" in result["error"] and not s.writes
        return
    if case == "bad_path":
        cmd[cmd.index("--backup") + 1] = os.fsencode(d) + b"/invalid-\xff"
    reads = s.reads
    env = None
    if case == "list_only" and sys.platform == "linux":
        runtime = d / "runtime"
        runtime.mkdir(mode=0o700, exist_ok=True)
        env = {**os.environ, "XDG_RUNTIME_DIR": str(runtime), "XDG_STATE_HOME": "relative"}
    report = run(*cmd, ok=case in ("success", "list_only", "append_only"), env=env)
    if case in (
        "changed_uid",
        "changed_model",
        "changed_fw",
        "changed_list",
        "changed_recipe",
        "stale",
        "no_consent",
        "remap",
        "superseded",
        "expired",
        "bad_path",
    ):
        assert not s.writes and not backup.exists()
        return
    saved = json.loads(backup.read_bytes())
    assert saved["inventory"] == before and saved["playlist"] == playlist
    if case == "list_only":
        assert s.writes == ["playlist"] and s.inv == before and s.pl == plan["playlist_after"]
        s.pl = copy.deepcopy(playlist)
        cmd[cmd.index("--backup") + 1] = d / "retry.json"
        replay = run(*cmd, ok=False)
        assert "pending plan" in replay["error"] and s.writes == ["playlist"]
        return
    assert plan["budget"]["required_frames"] == 28
    if case in ("lost_alloc", "collision", "rejected"):
        assert (
            s.writes == ["movies/new"] and "retry" in report["error"] and s.reads >= reads + 3
        )
        return
    pair = ["movies/new", "movies/full"]
    if case in ("lost_full", "corrupt", "overhead", "override"):
        assert s.writes == pair and s.pl == playlist, (case, s.writes, report)
        if case == "lost_full":
            assert "bytes unverified" in report["error"] and s.reads >= reads + 3
        return
    assert s.payloads == [
        (d / name / "movie.wrgb").read_bytes() for name in ("amber", "jade")
    ]
    assert s.inv["movies"][0] == original and s.inv["movies"][1]["id"] == 0
    if case == "append_only":
        assert s.writes == pair * 2 and s.pl == playlist
        return
    assert s.writes == pair * 2 + ["playlist"]
    if case == "wrong_list":
        assert "mismatch" in report["error"]
        return
    assert s.pl == plan["playlist_after"] and s.mode == "playlist"
    if case == "lost_list":
        assert "observed=true" in report["error"]
        return
    assert not report["playback_verified"] and len(report["verified_uploads"]) == 2
    run("library", "apply", *cmd[2:], ok=False)
    run("library", "plan", *args, ok=False)
    assert s.writes == pair * 2 + ["playlist"]
    snap = run("library", "plan", recipe_path, "--map", d / "map.json", "--snapshot", backup)
    assert snap["offline"] and plan["budget"] == snap["budget"] and "approval" not in snap


with (
    tempfile.TemporaryDirectory() as tmp,
    HTTPServer(("127.0.0.1", 0), Controller) as s,
    ExitStack() as cleanup,
):
    d = Path(tmp)
    key = hashlib.sha256(uid.encode()).hexdigest() + ".lock"
    if os.name == "nt":
        # Windows Known Folders are not redirected by changing HOME. Use a
        # unique synthetic controller and remove only its own lock files.
        lock_dir = Path(os.environ["LOCALAPPDATA"]) / "meowlights"
        legacy_dir = Path(os.environ["USERPROFILE"]) / ".meowlights"
    else:
        os.environ["HOME"] = tmp
        os.environ["XDG_STATE_HOME"] = str(d / "xdg-state")
        os.environ.pop("XDG_RUNTIME_DIR", None)
        lock_dir = d / (
            "Library/Application Support/meowlights"
            if sys.platform == "darwin"
            else ".local/state/meowlights"
        )
        legacy_dir = d / ".meowlights"
    lock = lock_dir / "controllers" / key
    had_legacy = legacy_dir.exists()
    if os.name == "nt":
        cleanup.callback(lock.unlink, missing_ok=True)
        cleanup.callback((legacy_dir / key).unlink, missing_ok=True)
    s.token = base64.b64encode(b"fixture!").decode()
    server = threading.Thread(target=s.serve_forever, args=(0.02,), daemon=True)
    server.start()
    (d / "map.json").write_text(json.dumps(layout))
    (d / "device.json").write_text(
        json.dumps(
            dict(
                ip="127.0.0.1",
                uid=uid,
                code=MODEL,
                fw=FIRMWARE,
                count=LEDS,
                playlist="LIST",
                http_port=s.server_port,
                udp_port=7777,
            )
        )
    )
    for name, value in [("amber", 100), ("jade", 200)]:
        source = d / (name + ".lua")
        source.write_text(f"return function() return {value},0,0,0 end")
        run(
            "export",
            source,
            "--map",
            d / "map.json",
            "--seconds",
            "1",
            "--fps",
            "10",
            "-o",
            d / name,
        )
    for case in (
        "superseded",
        "expired",
        *(("locked", "bad_path") if os.name == "posix" else ()),
        "space",
        "slots",
        "off",
        "rgb",
        "no_storage",
        "single_movie",
        "changed_uid",
        "changed_model",
        "changed_fw",
        "stale",
        "no_consent",
        "remap",
        "changed_list",
        "changed_recipe",
        "lost_alloc",
        "lost_full",
        "collision",
        "rejected",
        "corrupt",
        "overhead",
        "override",
        "wrong_list",
        "lost_list",
        "list_only",
        "append_only",
        "success",
    ):
        exercise(s, d, case, lock)
        print("PASS", case)
    assert lock.is_file() and legacy_dir.exists() == had_legacy
    if os.name == "posix":
        assert lock.parent.stat().st_mode & 0o077 == 0
        exercise(s, d, "legacy_locked", lock)
        print("PASS legacy_locked")
    wire = d / "amber" / "movie.wrgb"
    wire.write_bytes(b"X" + wire.read_bytes()[1:])
    reads = s.reads
    r = run(
        "library",
        "plan",
        d / "recipe.json",
        "--map",
        d / "map.json",
        "--device",
        d / "device.json",
        ok=False,
    )
    assert "digest" in r["error"] and s.reads == reads
    print("PASS corrupt local export")
    s.shutdown()
    server.join()
