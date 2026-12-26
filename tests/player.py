"""Loopback-only protocol fixture: no login to a real device, no discovery."""

import base64
import json
import os
import socket
import subprocess as sp
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

layout = json.loads(
    (Path(__file__).resolve().parents[1] / "examples/spruce.json").read_bytes()
)
count = len(layout["coordinates"])


class Controller(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, status=200, **fields):
        data = json.dumps({"code": 1000, **fields}).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def handle_request(self):
        s = self.server
        path = self.path.removeprefix("/xled/v1/")
        post = self.command == "POST"
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        if path == "gestalt" and not post:
            return self.reply(
                uuid=getattr(s, "uid", "fixture"),
                product_code="TEST",
                bytes_per_led=4,
                led_profile="RGBW",
                number_of_led=count,
            )
        if path == "login" and post:
            assert len(base64.b64decode(json.loads(body)["challenge"])) == 32
            s.sessions += 1
            s.raw = s.sessions.to_bytes(8, "big")
            s.header = base64.b64encode(s.raw).decode()
            return self.reply(authentication_token=s.header, **{"challenge-response": "echo"})
        if self.headers.get("X-Auth-Token") != s.header:
            return self.reply(401)
        if path == "verify" and post:
            assert json.loads(body)["challenge-response"] == "echo"
            return self.reply()
        if post:
            s.writes.append(path)
            if path == "led/mode":
                s.mode = json.loads(body)["mode"]
                if s.mode == "playlist":
                    s.position = 0
                return self.reply()
            if path == "playlist/current":
                assert s.mode == "playlist"
                if s.case == "reject_restore":
                    return self.reply(code=1101)
                s.position = json.loads(body)["id"]
                return self.reply()
            if path == "led/rt/frame":
                assert (
                    self.headers["Content-Type"] == "application/octet-stream"
                    and s.mode == "rt"
                )
                s.first = body
                return self.reply(code=1101 if s.case == "nack" else 1000)
        elif path == "fw/version":
            return self.reply(version="test")
        elif path == "led/layout/full":
            s.maps += 1
            if s.case == "remap" and s.maps >= 2:
                return self.reply(**{**layout, "coordinates": layout["coordinates"][::-1]})
            return self.reply(**getattr(s, "layout", layout))
        elif path == "playlist":
            return self.reply(
                unique_id="list", entries=[{"unique_id": i} for i in ["zero", "one"]]
            )
        elif path == "playlist/current":
            return self.reply(id=s.position, unique_id=["zero", "one"][s.position])
        elif path == "led/mode":
            return self.read_mode(s)
        return self.reply(404)

    def read_mode(self, s):
        if s.first and s.frames:
            if s.case == "override":
                s.mode = "off"
            if s.case == "reload" and s.sessions == 1:
                return self.reply(401)
        return self.reply(mode=s.mode)

    do_POST = do_GET = handle_request


def collect(udp, s):
    udp.settimeout(0.1)
    fragments = []
    while not s.done.is_set():
        try:
            data = udp.recv(2048)
        except TimeoutError:
            continue
        if len(data) < 12:
            s.errors.append("short fragment")
            return
        idx = data[11]
        if not (
            data[0] == 3
            and data[9:11] == b"\0\0"
            and idx == len(fragments)
            and len(data) == 12 + min(900, count * 4 - 900 * idx)
        ):
            s.errors.append("bad fragment")
            return
        fragments.append(data)
        if len(fragments) * 900 >= count * 4:
            if len({p[1:9] for p in fragments}) != 1:
                s.errors.append("torn session")
            s.frames.append(
                (int.from_bytes(data[1:9], "big"), b"".join(p[12:] for p in fragments))
            )
            fragments = []


def exercise(exe, case, folder):
    def put(name, obj):
        path = folder / name
        path.write_text(json.dumps(obj))
        return path

    with (
        HTTPServer(("127.0.0.1", 0), Controller) as s,
        socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp,
    ):
        udp.bind(("127.0.0.1", 0))
        s.case = case
        s.writes = []
        s.errors = []
        s.frames = []
        s.done = threading.Event()
        s.first = None
        s.position = 1
        s.mode = "off" if case == "off" else "playlist"
        s.sessions = s.maps = 0
        server = threading.Thread(target=s.serve_forever, args=(0.03,), daemon=True)
        reader = threading.Thread(target=collect, args=(udp, s), daemon=True)
        server.start()
        reader.start()
        device = put(
            "pin.json",
            dict(
                ip="127.0.0.1",
                uid="wrong" if case == "wrong" else "fixture",
                code="TEST",
                fw="test",
                count=count,
                playlist="list",
                http_port=s.server_port,
                udp_port=udp.getsockname()[1],
            ),
        )
        effect = folder / "test.lua"
        effect.write_text("return function() return 55,0,0,0 end")
        show = put("score.json", {"scenes": [{"file": "test.lua", "seconds": 1}]})
        cmd = [
            exe,
            "--json",
            "serve",
            show,
            "--map",
            put("layout.json", layout),
            "--device",
            device,
            "--duration",
            "4" if case == "reload" else "2",
        ]
        with sp.Popen(cmd, stdout=sp.PIPE, stderr=sp.PIPE, text=True) as proc:
            try:
                if case == "reload":
                    deadline = time.monotonic() + 5
                    while (
                        not s.frames and proc.poll() is None and time.monotonic() < deadline
                    ):
                        time.sleep(0.02)
                    effect.write_text("invalid syntax!")
                    time.sleep(1.1)
                    effect.write_text("return function() return 0,0,170,0 end")
                stdout, stderr = proc.communicate(timeout=10)
            finally:
                if proc.poll() is None:
                    proc.kill()
                s.shutdown()
                s.done.set()
                reader.join()
                server.join()
        report = json.loads(stdout)
        assert (proc.returncode == 0) == report["ok"] == (case == "reload"), (
            case,
            report,
            stderr,
        )
        assert not s.errors and getattr(s, "header", "unused") not in stdout + stderr
        if case in ("wrong", "off", "remap"):
            assert not s.writes and not s.frames
            if case == "wrong":
                assert s.sessions == 0
        else:
            assert s.first == bytes([0, 55, 0, 0]) * count and s.maps == 2
            if case == "override":
                assert s.mode == "off" and s.writes == ["led/mode", "led/rt/frame"]
            else:
                assert s.mode == "playlist" and s.position == 1
            if case == "nack":
                assert not s.frames
            if case == "reload":
                assert report["reloads"] == 1 and "reload rejected" in stderr, (
                    report,
                    stderr,
                )
                assert s.sessions == 2 and {t for t, _ in s.frames} == {1, 2}
                assert (
                    s.frames[0][1] == s.first
                    and s.frames[-1][1] == bytes([0, 0, 0, 170]) * count
                )
                assert any(0 < frame[1] < 55 and 0 < frame[3] < 170 for _, frame in s.frames)
                assert all(
                    frame == frame[:4] * count and (frame[1] or frame[3])
                    for _, frame in s.frames
                )
                print(
                    "reload stats:",
                    report["frames_processed"],
                    report["skipped"],
                    report["max_gap_us"],
                    "us",
                )
        print("PASS", case, len(s.frames), "UDP frames")


if __name__ == "__main__":
    exe = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as tmp:
        os.environ["HOME"] = os.environ["USERPROFILE"] = tmp
        for case in ("wrong", "off", "remap", "nack", "override", "reload"):
            exercise(exe, case, Path(tmp))
