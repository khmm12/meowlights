"""Run from the root of an unpacked binary distribution. No network or hardware."""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

exe = Path(sys.argv[1]).resolve()


def run(*args, ok=True):
    p = subprocess.run(
        [exe, "--json", *args],
        capture_output=True,
        check=False,
        timeout=90,
    )
    assert (p.returncode == 0) == ok, (args, p.stderr, p.stdout[:500])
    report = json.loads(p.stdout)
    assert report["ok"] == ok
    return report


with tempfile.TemporaryDirectory() as tmp:
    d = Path(tmp)
    demo = Path("effects/solstice.wasm").resolve()
    assert run("inspect")["leds"] == 360
    run("no-such-command", ok=False)
    malformed = d / "bad.json"
    malformed.write_text("{}")
    run("inspect", "--map", malformed, ok=False)
    assert run("export", demo, "-o", d / "broken", "--seconds", "3")["check_loop"]
    trap = d / "trap.rs"
    trap.write_text(
        "use meowlights::{Clock,Point,Rgbw}; fn shade(_:Point,_:Clock)->Rgbw {loop {}} meowlights::export!(shade);"
    )
    run("build", trap, "-o", d / "trap.wasm", ok=False)
    assert not (d / "trap.wasm").exists()
    run("new", "effect", d / "lua_wave", "--lang", "lua")
    report = run("export", d / "lua_wave.lua", "-o", d / "lua_frames")
    assert (
        report["engine"] == "lua54"
        and not report["check_loop"]
        and "wasm_sha256" not in report
    )
    script = Path("effects/fireflies.lua").resolve()
    recording = run("export", script, "-o", d / "fireflies")
    assert recording["endpoint_matches"] and recording["motion"]
    movie = run("preview", script, "-o", d / "fireflies.mp4")
    assert movie["wire_sha256"] == recording["wire_sha256"]
    invalid = d / "invalid.lua"
    invalid.write_text("return function() return 1,2,3 end")
    run("export", invalid, "-o", d / "rejected", ok=False)
    assert not (d / "rejected").exists()
    run("new", "effect", d / "glacier")
    run("new", "effect", d / "glacier", ok=False)
    run("build", d / "glacier.rs", "-o", d / "glacier.wasm")
    run("build", d / "glacier.rs", "-o", d / "glacier.wasm", ok=False)
    run("export", d / "glacier.wasm", "-o", d / "raw", "--max-frames", "299", ok=False)
    assert not (d / "raw").exists()
    report = run("export", d / "glacier.wasm", "-o", d / "raw")
    assert report["frames"] == 300 and report["motion"]
    (d / "no_suffix").write_bytes((d / "glacier.wasm").read_bytes())
    alias = run("export", d / "no_suffix", "-o", d / "alias")
    assert alias["wire_sha256"] == report["wire_sha256"]
    raw = (d / "raw/movie.wrgb").read_bytes()
    rows = (d / "raw/movie.xled").read_text().splitlines()
    assert rows[0] == "300 360 4 30" and len(rows) == 301
    assert len(raw) == 300 * 360 * 4 and bytes.fromhex("".join(rows[1:])) == raw
    run("export", demo, "-o", d / "raw", ok=False)
    assert raw == (d / "raw/movie.wrgb").read_bytes()
    run("export", demo, "-o", d / "oops", "--fps", "0", ok=False)
    run("export", d / "glacier.rs", "-o", d / "oops", ok=False)
    assert not (d / "oops").exists()
    run("preview", demo, "-o", d / "demo.mp4", "--fps", "15")
    run("preview", demo, "-o", d / "demo.mp4", ok=False)
    stream = json.loads(
        subprocess.check_output(
            ["ffprobe", "-v", "error", "-show_streams", "-of", "json", d / "demo.mp4"]
        )
    )["streams"][0]
    assert stream["codec_name"] == "h264" and int(stream["nb_frames"]) == 150
print("PASS: new, build, inspect, export, roundtrip, limits, collision, video")
