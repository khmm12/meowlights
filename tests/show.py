"""Exercise the full show, transitions, rejection and paced playback offline."""

import hashlib
import json
import subprocess as sp
import sys
import tempfile
from pathlib import Path

exe = Path(sys.argv[1]).resolve()


def run(*args, ok=True):
    p = sp.run([exe, "--json", *args], capture_output=True, timeout=60)
    r = json.loads(p.stdout)
    assert r["ok"] == ok == (p.returncode == 0), (args, r)
    return r


with tempfile.TemporaryDirectory() as tmp:
    d = Path(tmp)
    project = (
        "project",
        "examples/winter.meow.json",
        "--fps",
        "3",
        "--sheet",
        d / "sheet.jpg",
    )
    run(*project, "--export", d / "missing/out", ok=False)
    assert not list(d.iterdir())
    (d / "missing").mkdir()
    run(*project, "--export", d / "missing/../sheet.jpg", ok=False)
    assert not (d / "sheet.jpg").exists()
    run(*project, "--export", d / "missing/out")
    assert (d / "sheet.jpg").stat().st_size and (d / "missing/out/manifest.json").is_file()
    demo = Path("examples/show.json")
    info = run("show", demo, "--preview", d / "demo.mp4", "--export", d / "out")
    assert info["frames"] == 540 and info["seconds"] == 18
    assert (
        info["wire_sha256"] == hashlib.sha256((d / "out/movie.wrgb").read_bytes()).hexdigest()
    )
    assert (
        sp.check_output(
            [
                "ffprobe",
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=nb_frames",
                "-of",
                "csv=p=0",
                d / "demo.mp4",
            ]
        ).strip()
        == b"540"
    )
    assert info == run("serve", demo, "--duration", "1")["initial"]
    run("serve", demo, "--device", d / "unused", ok=False)
    run("show", demo, "--export", d / "out", ok=False)
    inp = d / "scene.json"
    (d / "down.wasm").write_bytes(Path("transitions/cascade.wasm").read_bytes())
    (d / "red.lua").write_text("return function() return 255,0,0,0 end")
    (d / "blue.lua").write_text("return function() return 0,0,255,0 end")
    layout = d / "map.json"
    layout.write_text(
        json.dumps(
            {
                "source": "2d",
                "synthesized": False,
                "coordinates": [{"x": 1, "y": 1}, {"x": 0, "y": 0}, {"x": 1, "y": 1}],
            }
        )
    )
    mask = {"file": "down.wasm", "feather": 0.2}
    score = {
        "fade_ms": 1000,
        "scenes": [
            {"seconds": 2, "file": name + ".lua", "transition": mask}
            for name in ("red", "blue")
        ],
    }
    inp.write_text(json.dumps(score))
    run("show", inp, "--map", layout, "--export", d / "mapped", "--fps", "2")
    raw = (d / "mapped/movie.wrgb").read_bytes()
    red = bytes([0, 255, 0, 0])
    blue = bytes([0, 0, 0, 255])
    assert raw == b"".join(
        [
            blue * 3,
            red + blue + red,
            red * 3,
            red * 3,
            red * 3,
            blue + red + blue,
            blue * 3,
            blue * 3,
        ]
    )
    for invalid in [0, -1, 1, 1.1]:
        mask["feather"] = invalid
        inp.write_text(json.dumps(score))
        run("show", inp, ok=False)
    mask["feather"] = 0.2
    score["fade_ms"] = 2001
    inp.write_text(json.dumps(score))
    run("show", inp, ok=False)
    bad = d / "bad.rs"
    bad.write_text(
        "use meowlights::Point; fn arrival(_:Point)->f32{f32::NAN} meowlights::transition!(arrival);"
    )
    run("build", bad, "--transition", "-o", d / "bad.wasm", ok=False)
    assert not (d / "bad.wasm").exists()
print("PASS: clock, mixed show, H264, masks, timing, aliases, wrap, invalid assets")
