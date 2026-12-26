"""Exercise the packaged CLI over MCP stdio, without live devices."""

import asyncio
import base64
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client

CLI = str(Path(sys.argv[1]).resolve())
WAVE = "return function(x,y,z,u,t) return 120+110*math.sin(2*math.pi*(y-t)),20,0,0 end"


async def test(root):
    params = StdioServerParameters(command=CLI, args=["mcp", "--workspace", str(root)])
    async with stdio_client(params) as (read, write), ClientSession(read, write) as session:
        hello = await session.initialize()
        assert hello.server_info.name == "meowlights"
        names = {t.name for t in (await session.list_tools()).tools}
        assert names == {
            "list_targets",
            "inspect_layout",
            "list_effects",
            "read_effect",
            "save_effect",
            "validate_effect",
            "analyze_effect",
            "preview_effect",
            "save_playlist",
            "preview_playlist",
        }, names

        async def call(tool, bad=False, **args):
            result = await session.call_tool(tool, args)
            assert result.content[0].type == "text"
            assert bool(result.is_error) == bad, (tool, result.content[0].text)
            if bad:
                return None
            data = json.loads(result.content[0].text)
            if tool.startswith("preview_"):
                image = result.content[1]
                assert image.type == "image"
                assert image.mime_type == "image/jpeg"
                assert (
                    base64.b64decode(image.data, validate=True)
                    == Path(data["sheet"]).read_bytes()
                )
            return data

        assert (await call("list_targets"))["targets"][0]["simulated"]
        assert (await call("inspect_layout"))["surface"] == "3d"
        await call("save_effect", bad=True, name="../escape.lua", source=WAVE)
        await call("validate_effect", bad=True, name="bad.lua", source="while true do end")
        await call("validate_effect", name="wave.lua", source=WAVE)
        first = await call("save_effect", name="wave.lua", source=WAVE)
        revision = first["revision"]
        await call("list_effects", bad=True, revision="../outside")
        second = await call(
            "save_effect",
            revision=revision,
            name="gold.lua",
            source="return function() return 255,120,0,10 end",
        )
        assert (await call("list_effects", revision=revision))["effects"] == ["wave.lua"]
        assert (await call("read_effect", revision=revision, name="wave.lua"))[
            "source"
        ] == WAVE
        sample = dict(
            revision=second["revision"], name="wave.lua", seconds=1, fps=12, seed=42
        )
        info = await call("analyze_effect", **sample)
        assert info["motion"] and info["endpoint_matches"]
        still = await call("analyze_effect", **dict(sample, name="gold.lua"))
        assert not still["motion"] and still["check_loop"]
        assert (await call("preview_effect", **sample))["wire_sha256"] == info["wire_sha256"]
        await call(
            "save_playlist",
            bad=True,
            revision=second["revision"],
            playlist={"scenes": [{"file": "../other.lua", "seconds": 1}]},
        )
        score = {
            "fade_ms": 500,
            "scenes": [{"file": name, "seconds": 1} for name in ["wave.lua", "gold.lua"]],
        }
        show = await call("save_playlist", revision=second["revision"], playlist=score)
        report = await call("preview_playlist", revision=show["revision"], fps=12, video=True)
        assert report["frames"] == 24 and Path(report["video"]).stat().st_size > 1000
        project = Path(show["project"])
        moved = root / "copy.json"
        moved.write_bytes(project.read_bytes())
        out = subprocess.check_output(
            [
                CLI,
                "--json",
                "project",
                str(moved),
                "--fps",
                "12",
                "--export",
                str(root / "movie"),
            ]
        )
        assert json.loads(out)["wire_sha256"] == report["wire_sha256"]
        imported = json.loads(
            subprocess.check_output(
                [CLI, "--json", "project", str(moved), "--import-into", str(root / "fresh")]
            )
        )
        assert imported["revision"] == show["revision"]
        assert Path(imported["project"]).read_bytes() == moved.read_bytes()
        await call(
            "save_playlist",
            bad=True,
            revision=revision,
            playlist={"scenes": [{"file": "missing.lua", "seconds": 1}]},
        )
        # Compiled masks and effects remain usable without paths or a compiler in MCP.
        mixed = revision
        for name, file in [
            ("tide.wasm", "effects/tide.wasm"),
            ("helix.mask.wasm", "transitions/helix.wasm"),
        ]:
            encoded = base64.b64encode(Path(file).read_bytes()).decode()
            mixed = (await call("save_effect", revision=mixed, name=name, source=encoded))[
                "revision"
            ]
        score["scenes"][0]["transition"] = {"file": "helix.mask.wasm", "feather": 0.3}
        score["scenes"][1]["file"] = "tide.wasm"
        mixed_show = await call("save_playlist", revision=mixed, playlist=score)
        preview = await call("preview_playlist", revision=mixed_show["revision"], fps=12)
        assert preview["frames"] == 24 and preview["motion"]
        assert preview["wire_sha256"] != report["wire_sha256"]
        project.write_bytes(Path(first["project"]).read_bytes())
        await call("list_effects", bad=True, revision=show["revision"])
        print("MCP tools:", len(names), "; playlist and CLI agree:", report["wire_sha256"])


with tempfile.TemporaryDirectory() as tmp:
    asyncio.run(test(Path(tmp)))
