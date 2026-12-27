"""Exercise YAML edits through the SDK on a loopback server without a controller."""

import asyncio
import json

from config import WINTER, pair, sandbox
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client

TOOLS = {"get_config", "assign_playlist", "set_scene_transition"}


async def session(cli, path, profile):
    params = StdioServerParameters(
        command=str(cli.exe),
        args=["mcp", "--workspace", str(cli.root / "workspace"), "--profile", str(profile)],
    )
    async with stdio_client(params) as (r, w), ClientSession(r, w) as c:
        await c.initialize()
        names = {t.name for t in (await c.list_tools()).tools}
        if profile != cli.profile:
            assert names.isdisjoint(TOOLS), names
            return
        assert TOOLS <= names, names

        async def call(tool, bad=False, **args):
            response = await c.call_tool(tool, args)
            text = response.content[0].text
            assert bool(response.is_error) == bad, (tool, text[:260])
            if not bad:
                return json.loads(text)

        original = path.read_bytes()
        score = path.parent / "playlists/winter.yaml"
        current = await call("get_config")
        assert current["devices"]["fir"]["playlist"] == "winter" and not current["read_only"]
        assert set(current["playlists"]) == {"winter", "summer"}
        rev = current["revision"]
        edited = await call(
            "set_scene_transition",
            playlist="winter",
            scene_index=1,
            kind="cascade",
            duration="750ms",
            feather=0.35,
            if_revision=rev,
        )
        scenes = edited["playlists"]["winter"]["scenes"]
        assert scenes[1]["transition"] == {
            "type": "cascade",
            "duration": "750ms",
            "feather": 0.35,
        }
        assert scenes[2] == current["playlists"]["winter"]["scenes"][2]
        assert edited["revision"] != rev and path.read_bytes() == original
        assert score.read_text() != WINTER and "# final scene" in score.read_text()
        assert cli.run("config", "get", "--config", path)["revision"] == edited["revision"]

        before = score.read_bytes()
        assignment = {"id": "fir", "playlist": "summer"}
        await call("assign_playlist", **assignment, if_revision=rev, bad=True)
        assert path.read_bytes() == original
        assigned = await call("assign_playlist", **assignment, if_revision=edited["revision"])
        assert assigned["revision"] != edited["revision"]
        assert (await call("get_config"))["revision"] == assigned["revision"]
        local = cli.run("config", "get", "--config", path)
        assert local["revision"] == assigned["revision"]
        assert local["devices"]["fir"]["playlist"] == "summer"
        assert score.read_bytes() == before and "# leave this here" in path.read_text()
        print("PASS MCP role gates, transition, stale write, reassignment and local readback")


if __name__ == "__main__":
    with sandbox() as (cli, path):
        cli.admin("init", "--config", path, "--tls")
        with cli.server("--config", path):
            for role in ("reader", "author"):
                asyncio.run(session(cli, path, pair(cli, role)))
            asyncio.run(session(cli, path, cli.profile))
