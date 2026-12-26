"""Optional: compare saved maps with the offline Go reference. No device I/O."""

import argparse
import json
import subprocess as sp
import tempfile
from pathlib import Path

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("cli", type=Path)
p.add_argument("reference", type=Path)
p.add_argument("maps", type=Path, nargs="+")
args = p.parse_args()
cli = args.cli.resolve()
go = args.reference.resolve()
for path in args.maps:
    m = json.loads(path.read_bytes())
    n = len(m["coordinates"])
    m["coordinates"].reverse()
    for name, seconds in [("solstice", 10), ("tide", 8), ("ribbons", 6)]:
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            effect = Path("effects", name + ".wasm").resolve()
            flipped = folder / "reverse.json"
            flipped.write_text(json.dumps(m))
            plan = folder / "show.json"
            plan.write_text(
                json.dumps(
                    {
                        "fade_ms": 0,
                        "scenes": [{"file": str(effect), "seed": 42, "seconds": seconds}],
                    }
                )
            )

            def export(mapfile, dest, effect=effect, seconds=seconds):
                result = json.loads(
                    sp.check_output(
                        [
                            cli,
                            "--json",
                            "export",
                            effect,
                            "--seconds",
                            str(seconds),
                            "--map",
                            mapfile,
                            "-o",
                            dest,
                        ]
                    )
                )
                assert result["ok"] and result["endpoint_matches"] and result["motion"], (
                    result
                )
                return (dest / "movie.wrgb").read_bytes()

            wire = export(path, folder / "a")
            reverse = export(flipped, folder / "b")
            ref = sp.check_output([go, "-map", path, "-show", plan, "-fps", "30"])
            assert wire == ref and len(wire) == seconds * 30 * n * 4
            assert all(
                reverse[c::4]
                == b"".join(
                    wire[k + c : k + 4 * n : 4][::-1] for k in range(0, len(wire), 4 * n)
                )
                for c in range(4)
            )
            print(
                path.name,
                name,
                seconds * 30,
                "frames",
                len(wire),
                "bytes, Go and reverse OK",
            )
    # Compare complete cycles including every spatial mask and loop wrap.
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        plan = folder / "mixed.json"
        scenes = []
        for name, mask in [("solstice", "split"), ("ribbons", "helix"), ("tide", "cascade")]:
            scenes.append(
                {
                    "file": f"effects/{name}.wasm",
                    "seed": 42,
                    "seconds": 4,
                    "transition": {"file": f"transitions/{mask}.wasm", "feather": 0.25},
                }
            )
        for kind in ["effects", "transitions"]:
            (folder / kind).mkdir()
            for asset in Path(kind).glob("*.wasm"):
                (folder / asset).write_bytes(asset.read_bytes())
        plan.write_text(json.dumps({"fade_ms": 1450, "scenes": scenes}))
        dest = folder / "frames"
        sp.check_output([cli, "show", plan, "--map", path, "--export", dest])
        actual = (dest / "movie.wrgb").read_bytes()
        reference = sp.check_output([go, "-map", path, "-show", plan, "-fps", "30"])
        assert reference == actual, (
            len(reference),
            len(actual),
            sum(a != b for a, b in zip(reference, actual, strict=True)),
        )
        print(path.name, "spatial", len(actual) // (4 * n), "frames, Go OK")
