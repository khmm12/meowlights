"""One connected MCP process, two pinned maps and one revision workspace."""

import asyncio
import json
import os
import sys
import tempfile
from pathlib import Path

from follow import CLI
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from rig import FPS, WAVE, request, studio_rig


async def exercise(cli):
    params = StdioServerParameters(
        command=str(cli.exe),
        args=[
            "mcp",
            "--workspace",
            str(cli.root / "workspace"),
            "--profile",
            str(cli.profile),
        ],
    )
    async with stdio_client(params) as (r, w), ClientSession(r, w) as client:
        await client.initialize()
        tools = {t.name: t for t in (await client.list_tools()).tools}

        assert {
            "list_devices",
            "discover_devices",
            "assign_playlist",
            "get_config",
        }.isdisjoint(tools)
        audition_schema = tools["play_effects"].input_schema
        assert set(audition_schema["properties"]) == {
            "target",
            "instance",
            "session",
            "effects",
        }
        assert set(audition_schema["required"]) == {"instance", "session", "effects"}

        async def call(tool, bad=False, **args):
            result = await client.call_tool(tool, args)
            text = result.content[0].text
            assert bool(result.is_error) == bad, (tool, text[:300])
            if not bad:
                return json.loads(text)

        async def needs_target(tool, **args):
            assert "target" in tools[tool].input_schema["properties"], tool
            await call(tool, bad=True, **args)
            await call(tool, target="missing", bad=True, **args)

        listed = (await call("list_targets"))["targets"]
        status = await call("player_status")
        assert len(listed) == len(status["targets"]) == 2
        targets = {s["id"]: s for s in status["targets"]}
        assert set(targets) == {s["id"] for s in listed} == {"fir", "wall-2"}
        await call("player_status", bad=True, target="missing")
        await needs_target("inspect_layout")
        for item in listed:
            name = item["id"]
            assert await call("player_status", target=name) == targets[name]
            inspected = await call("inspect_layout", target=name)
            for key in ("map_sha256", "leds", "simulated", "surface"):
                assert item[key] == inspected[key] == targets[name]["target"][key]

        fir, wall = targets["fir"], targets["wall-2"]
        revision = fir["approved"][0]["revision"]
        assert (await call("list_projects"))["revisions"] == [revision]
        assert (await call("pull_project", revision=revision))["revision"] == revision
        assert (await call("read_effect", revision=revision, name="wave.lua"))[
            "source"
        ] == WAVE

        # Sampling must use the requested map, not simply the first workspace.
        # Only the flat wall has zero depth at every site.
        plane = dict(
            name="plane.lua",
            source="return function(x,y,z) if z~=0 then return nil end return 1,2,3,4 end",
        )
        await needs_target("validate_effect", name="wave.lua", source=WAVE)
        await needs_target("save_effect", revision=revision, name="wave.lua", source=WAVE)
        await call("validate_effect", target="fir", bad=True, **plane)
        await call("save_effect", target="fir", revision=revision, bad=True, **plane)
        await call("validate_effect", target="wall-2", **plane)
        draft = (await call("save_effect", target="wall-2", revision=revision, **plane))[
            "revision"
        ]
        assert draft != revision
        assert "plane.lua" in (await call("list_effects", revision=draft))["effects"]
        assert (await call("push_project", revision=draft))["revision"] == draft

        sample = dict(revision=draft, name="wave.lua", seconds=1, fps=FPS)
        await needs_target("analyze_effect", **sample)
        await needs_target("preview_effect", **sample)
        await needs_target("preview_playlist", revision=draft, fps=FPS)
        # The added asset is unused by the playlist. Render the same draft on
        # both maps, comparing against independently rendered wire bytes.
        project = ("project", cli.root / "fir.json", "--fps", str(FPS))
        capture = cli.root / "fir.pinned.json"
        capture.write_bytes(request(cli.profile, "targets/fir/geometry"))
        offline = cli.run(*project, "--map", capture)
        assert offline["revision"] == revision
        assert offline["score_sha256"] == fir["approved"][0]["score_sha256"]
        expected = {
            "fir": offline["wire_sha256"],
            "wall-2": cli.run(*project, "--map", cli.root / "wall.map.json")["wire_sha256"],
        }
        assert expected["fir"] != expected["wall-2"]
        for name, digest in expected.items():
            analysis = await call("analyze_effect", target=name, **sample)
            effect = await call("preview_effect", target=name, **sample)
            show = await call("preview_playlist", target=name, revision=draft, fps=FPS)
            for report in (analysis, effect, show):
                assert report["map_sha256"] == targets[name]["target"]["map_sha256"]
            assert analysis["wire_sha256"] == effect["wire_sha256"]
            assert show["wire_sha256"] == digest

        await needs_target("play_project", revision=revision, instance=fir["instance"])
        await call(
            "play_project", target="fir", revision=draft, instance=fir["instance"], bad=True
        )
        await call(
            "play_project",
            target="fir",
            revision=revision,
            instance=wall["instance"],
            bad=True,
        )
        started = await call(
            "play_project",
            target="wall-2",
            revision=wall["approved"][0]["revision"],
            instance=wall["instance"],
        )
        session = started["session"]
        await needs_target("stop_player", session=session)
        await call("stop_player", target="fir", session=session, bad=True)
        for _ in range(60):
            current = await call("player_status", target="wall-2")
            assert current["session"] == session
            if current["state"] == "playing" and current["frames"] > 0:
                break
            await asyncio.sleep(0.05)
        else:
            raise AssertionError("no MCP playback progress")

        effects = [
            {"effect": "wave", "seconds": 1, "seed": 0},
            {"effect": "wave", "seconds": 1},
        ]
        audition = dict(instance=wall["instance"], session=session, effects=effects)
        await needs_target("play_effects", **audition)
        wrong_instance = dict(audition, instance=fir["instance"])
        await call("play_effects", target="fir", bad=True, **wrong_instance)
        await call("play_effects", target="wall-2", bad=True, **wrong_instance)
        await call(
            "play_effects",
            target="wall-2",
            bad=True,
            **dict(audition, effects=[{"effect": "wave.lua", "seconds": 1}]),
        )
        played = await call("play_effects", target="wall-2", **audition)
        assert (
            played["ok"] is True and played["session"] == session and played["seconds"] == 2
        )
        explicit, generated = played["effects"]
        assert explicit == effects[0]
        seed = generated["seed"]
        assert type(seed) is int and 0 <= seed <= 0xFFFFFFFF
        assert generated == {**effects[1], "seed": seed}

        current = await call("player_status", target="wall-2")
        for _ in range(60):
            after = await call("player_status", target="wall-2")
            assert after["session"] == session and after["state"] == "playing"
            if after["frames"] > current["frames"]:
                break
            await asyncio.sleep(0.05)
        else:
            raise AssertionError("MCP audition interrupted playback progress")
        assert (await call("player_status", target="fir"))["state"] == "idle"
        await call("stop_player", target="wall-2", session=session)
        assert all(s["state"] == "idle" for s in (await call("player_status"))["targets"])
    print(
        "PASS MCP: two maps in one process, shared drafts, targeted previews, controls and auditions"
    )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        os.environ["HOME"] = os.environ["USERPROFILE"] = tmp
        cli = CLI(Path(sys.argv[1]).resolve(), Path(tmp))
        cli.init()
        with cli.server("--rig", studio_rig(cli.root), "--fps", str(FPS)):
            cli.remote("push", cli.root / "fir.json")
            asyncio.run(exercise(cli))
