"""Onboard a loopback Twinkly over native discovery. Never send a LAN broadcast."""

import hashlib
import json
import os
import socket
import sys
import tempfile
import threading
from contextlib import contextmanager
from pathlib import Path

from follow import CLI, LOOPBACK, controller, put, wait_for
from player import count, layout
from rig import WAVE, studio_rig


@contextmanager
def broadcast(pin):
    info = json.loads(pin.read_bytes())
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind((LOOPBACK, 0))
        sock.settimeout(0.1)
        done = threading.Event()

        def answer():
            while not done.is_set():
                try:
                    packet, addr = sock.recvfrom(1024)
                except TimeoutError:
                    continue
                if packet == b"\x01discover":
                    reply = socket.inet_aton(LOOPBACK)[::-1] + b"OKTwinkly_A1234B\x00"
                    for data in (b"bad", reply, reply):
                        sock.sendto(data, addr)

        thread = threading.Thread(target=answer, daemon=True)
        thread.start()
        try:
            yield (
                "--discovery-fixture",
                f"{sock.getsockname()[1]},{info['http_port']},{info['udp_port']}",
            )
        finally:
            done.set()
            thread.join(1)
            assert not thread.is_alive()


@contextmanager
def busy():
    import fcntl

    key = hashlib.sha256(b"fixture").hexdigest() + ".lock"
    with (Path.home() / ".local/state/meowlights/controllers" / key).open("r+b") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def factory(cli):
    from config import tree

    cli.init()
    line = dict(
        source="linear", synthesized=True, coordinates=[dict(x=i, y=i) for i in range(count)]
    )
    with controller(cli.root, "success", capture=line) as (s, pin), broadcast(pin) as fixture:
        local = ("--state", cli.state, *fixture)
        registry = cli.state / "devices.json"
        saved = cli.run("device", "add", "fixture", "--id", "strip", *local)["device"]
        assert saved["surface"] == "linear" and not s.playlist_reads
        old = registry.read_bytes()
        capture = ("device", "capture-layout", "strip", *local)
        cli.run(*capture, "--managed", bad=True)
        assert registry.read_bytes() == old
        s.layout = layout
        cli.run("device", "refresh", "strip", *local)
        assert (
            json.loads(registry.read_bytes())["devices"]["strip"]["layout"]["source"]
            == "linear"
        )
        path = tree(cli.root / "config", "127.0.0.1:7491")
        before = registry.read_bytes()
        reads = s.maps
        cli.run(*capture, bad=True)
        cli.run(*capture, "--config", path, "--managed", bad=True)
        # YAML calls this UID 'fir', not 'strip'. Check before contacting it.
        cli.run(*capture, "--config", path, bad=True)
        assert registry.read_bytes() == before and s.maps == reads
        path.write_text(path.read_text().split("    playlist:")[0])
        mapped = cli.run(*capture, "--config", path)["device"]
        assert mapped["surface"] == layout["source"]
        after = registry.read_bytes()
        assert (
            json.loads(after)["devices"]["strip"]["pin"]
            == json.loads(old)["devices"]["strip"]["pin"]
        )
        cli.run(*capture, "--managed", bad=True)
        assert registry.read_bytes() == after and not s.playlist_reads and not s.writes
        print(
            "PASS factory strip, explicit first camera map, no implicit remap or playlist reads"
        )


def standalone(cli):
    cli.init()
    local = ("--state", cli.state)
    with controller(cli.root, "remap") as (bad, pin), broadcast(pin) as fixture:
        cli.run("device", "add", "fixture", "--id", "fir", *local, *fixture, bad=True)
        assert bad.maps == 2 and not bad.writes and not (cli.state / "devices.json").exists()
    with controller(cli.root, "success") as (s, pin), broadcast(pin) as fixture:
        cli.run("device", "add", "fixture", "--id", "fir", *local, *fixture)
        example = Path(__file__).resolve().parents[1] / "examples/relay-fir.json"
        cli.run("device", "assign", "fir", "--show", example, *local)
        [entry] = cli.run("device", "list", *local)["devices"]
        assert entry["assigned"] and entry["id"] == "fir" and s.sessions == 1 and not s.writes
        registry = cli.state / "devices.json"
        with cli.server("--manage-devices", *fixture, "--fps", "17"):
            assert json.loads(registry.read_bytes())["fps"] == 17
            cli.run("device", "assign", "fir", "--show", example, *local)
            info = cli.remote("--target", "fir", "status")
            assert info["approved"][0]["fps"] == 17
            assert info["approved"][0]["source"] == "local_show" and not s.writes
        if sys.platform == "linux":
            cfg = json.loads(registry.read_bytes())
            wall = json.loads(registry.read_bytes())["devices"]["fir"]
            wall["pin"].update(uid="other", ip="127.0.0.2")
            wall["assignment"] = None
            cfg["devices"]["wall"] = wall
            cfg["devices"]["fir"]["assignment"]["follow_playlist"] = True
            put(registry, cfg)
            with busy(), cli.server("--manage-devices", *fixture, pair=False):
                [target] = cli.remote("status")["targets"]
                assert target["id"] == "wall" and not s.writes
                print("PASS busy first controller does not block independent startup")
        print(
            "PASS standalone / unstable layout rejection, saved map and local Relay playlist without an agent"
        )


def exercise(cli):
    root = cli.root
    cli.init()
    rig = studio_rig(root)

    def device(*args, bad=False):
        return cli.run("device", *args, "--profile", cli.profile, bad=bad)

    def status():
        return cli.remote("--target", "fir", "status")

    with controller(root, "success") as (s, pin), broadcast(pin) as fixture:
        opts = ("--manage-devices", *fixture)
        cli.admin("run", *opts, "--rig", rig, bad=True)
        with cli.server():
            device("list", bad=True)
        with cli.server(*opts, pair=False):
            invite, author = root / "invite", root / "author.json"
            cli.admin("invite", "--role", "author", "-o", invite)
            cli.run("pair", invite, "--profile", author)
            cli.run("device", "discover", "--profile", author, bad=True)
            cli.run(
                "device",
                "discover",
                "--profile",
                cli.profile,
                "--address",
                LOOPBACK,
                bad=True,
            )
            assert s.contacts == 0
            direct = cli.run("device", "discover", *fixture)
            assert direct == device("discover")
            [found] = direct["devices"]
            assert found["uid"] == "fixture" and s.sessions == 0
            device("add", "missing", "--id", "fir", bad=True)
            assert s.sessions == 0
            device("add", found["name"], "--id", "fir")
            [item] = device("list")["devices"]
            assert item["id"] == "fir" and not item["assigned"]
            device("add", "fixture", "--id", "copy", bad=True)
            s.uid = "unrelated"
            device("refresh", "fir", bad=True)
            s.uid = "fixture"
            device("refresh", "fir")
            assert s.sessions == 1 and not s.writes and not s.frames
            assert not status()["approved"]
            print(
                "PASS opt-in, operator-only, local/remote discovery, deduplication, explicit capture, refresh"
            )
            rev = cli.remote("push", root / "fir.json")["revision"]
            device("assign", "fir", "0" * 64, bad=True)
            device("assign", "fir", rev)
            current = status()
            assert current["approved"][0]["revision"] == rev and not s.writes
            play = cli.remote(
                "--target", "fir", "play", rev, "--instance", current["instance"]
            )
            wait_for("live frames", lambda: len(s.frames) > 3)
            new = cli.remote("push", root / "wall.json")["revision"]
            change = device("assign", "fir", new)
            assert change["pending"] and status()["session"] == play["session"]
            cli.remote("--target", "fir", "stop", play["session"])
            wait_for("deferred edit", lambda: status()["approved"][0]["revision"] == new)
            cli.remote(
                "--target", "fir", "play", rev, "--instance", current["instance"], bad=True
            )
            assert s.mode == "playlist" and s.position == 1
            print(
                "PASS revision approval, real UDP, deferred reassignment, restoration and stale instance"
            )
            score = put(root / "score.json", {"scenes": [{"file": "wave.lua", "seconds": 1}]})
            (root / "wave.lua").write_text(WAVE)
            cli.run("device", "assign", "fir", "--state", cli.state, "--show", score)
            wait_for(
                "local score", lambda: status()["approved"][0].get("source") == "local_show"
            )
            assert str(root) not in json.dumps(device("list"))
            assert len(cli.remote("list")["revisions"]) == 2
            registry = cli.state / "devices.json"
            before = registry.read_bytes()
            cli.run("device", "assign", "fir", "--state", cli.state, "--show", rig, bad=True)
            assert registry.read_bytes() == before
            old = status()
            registry.write_bytes(b"not-json")
            wait_for(
                "invalid registry warning",
                lambda: b"could not reconcile" in (root / "server.log").read_bytes(),
            )
            assert status() == old
            registry.write_bytes(before)
            (root / "wave.lua").write_text("return function() return 7,9,0,1 end")
            cli.run("device", "assign", "fir", "--state", cli.state, "--show", score)
            wait_for("same-path reapproval", lambda: status()["instance"] != old["instance"])
            assert status()["approved"][0]["revision"] != old["approved"][0]["revision"]
        with cli.server(*opts, pair=False):
            assert status()["approved"][0]["source"] == "local_show"
            writes = list(s.writes)
            if sys.platform == "linux":
                instance = status()["instance"]
                with busy():
                    assert device("assign", "fir", new, "--follow-playlist")["pending"]
                    assert status()["instance"] == instance
                    assert device("list")["devices"][0]["pending"]
            else:
                device("assign", "fir", new, "--follow-playlist")
            wait_for("follower login", lambda: status().get("controller_mode") == "playlist")
            assert status()["following"] and s.writes == writes
            device("assign", "fir", rev, "--follow-playlist")
            wait_for(
                "lease transfer",
                lambda: status()["approved"][0]["revision"] == rev
                and status().get("controller_mode") == "playlist",
            )
            device("assign", "fir", rev)
            wait_for("follower retirement", lambda: not status().get("following"))
            assert s.writes == writes
            cfg = json.loads(registry.read_bytes())
            cfg["devices"]["fir"]["pin"]["ip"] = "127.0.0.2"
            prev = status()["instance"]
            put(registry, cfg)
            wait_for("stale IP", lambda: status()["instance"] != prev)
            stale = status()["instance"]
            cli.remote("--target", "fir", "play", rev, "--instance", stale)
            wait_for("preflight failure", lambda: status()["state"] == "failed")
            assert not device("refresh", "fir")["pending"]
            assert status()["instance"] != stale and status()["state"] == "idle"
            assert s.writes == writes
            print(
                "PASS busy replacement, follower lease transfer and DHCP recovery after failure"
            )
            print(
                "PASS local file approval, validation before commit, persistence, no implicit publication"
            )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as td:
        os.environ["HOME"] = os.environ["USERPROFILE"] = td
        os.environ["XDG_STATE_HOME"] = str(Path(td) / "xdg")
        exe = Path(sys.argv[1]).resolve()
        strip = Path(td) / "strip"
        strip.mkdir()
        factory(CLI(exe, strip))
        first = Path(td) / "standalone"
        first.mkdir()
        standalone(CLI(exe, first))
        exercise(CLI(exe, Path(td)))
