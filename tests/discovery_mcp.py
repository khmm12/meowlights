"""Exercise the onboarding tools from an empty managed server, not a local LAN."""

import asyncio
import json
import os
import sys
import tempfile
from pathlib import Path

from discovery import broadcast
from follow import CLI, controller, wait_for
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from player import count
from rig import studio_rig

TOOLS = {
    "discover_devices",
    "list_devices",
    "add_device",
    "refresh_device",
    "assign_playlist",
}


async def session(cli, profile, stage):
    params = StdioServerParameters(
        command=str(cli.exe),
        args=["mcp", "--workspace", str(cli.root / "workspace"), "--profile", str(profile)],
    )
    async with stdio_client(params) as (r, w), ClientSession(r, w) as c:
        await c.initialize()
        tools = {t.name for t in (await c.list_tools()).tools}

        async def call(tool, bad=False, **args):
            response = await c.call_tool(tool, args)
            text = response.content[0].text
            assert bool(response.is_error) == bad, (tool, text[:260])
            if not bad:
                return json.loads(text)

        if stage in ("reader", "author"):
            assert not tools.intersection(TOOLS)
            assert not (await call("list_targets"))["targets"]
            [rev] = (await call("list_projects"))["revisions"]
            assert (await call("pull_project", revision=rev))["revision"] == rev
            assert (await call("read_effect", revision=rev, name="wave.lua"))["source"]
            await call("preview_playlist", revision=rev, bad=True)
            if stage == "author":
                assert (await call("push_project", revision=rev))["revision"] == rev
            else:
                assert "push_project" not in tools
            return
        assert TOOLS.issubset(tools), tools
        if stage == "mixed":
            [mapped] = (await call("list_targets"))["targets"]
            assert mapped["id"] == "fir"
            targets = (await call("player_status"))["targets"]
            assert {t["id"] for t in targets} == {"fir", "bare"}
            assert (
                next(t for t in targets if t["id"] == "bare")["target"]["surface"]
                == "unmapped"
            )
            await call("inspect_layout", target="bare", bad=True)
            rev = cli.remote("push", cli.root / "fir.json")["revision"]
            await call(
                "assign_playlist", id="bare", revision=rev, follow_playlist=False, bad=True
            )
            return
        if stage == "add":
            assert not (await call("list_devices"))["devices"]
            await call("discover_devices", bad=True, address="127.0.0.1")
            [item] = (await call("discover_devices"))["devices"]
            assert item["uid"] == "fixture"
            await call("add_device", selector=item["uid"], id="fir")
            await call("refresh_device", id="fir")
            [registered] = (await call("list_devices"))["devices"]
            assert registered["id"] == "fir" and not registered["assigned"]
        else:
            info = await call("inspect_layout", target="fir")
            assert info["leds"] == count
            rev = cli.remote("push", cli.root / "fir.json")["revision"]
            await call("assign_playlist", id="fir", revision=rev, follow_playlist=False)
            status = await call("player_status", target="fir")
            assert status["approved"][0]["revision"] == rev and status["state"] == "idle"


def exercise(cli):
    cli.init()
    studio_rig(cli.root)
    with (
        controller(cli.root, "success") as (s, pin),
        broadcast(pin) as fixture,
        cli.server("--manage-devices", *fixture),
    ):
        cli.remote("push", cli.root / "fir.json")
        for role in ("reader", "author"):
            invite, profile = cli.root / f"{role}.invite", cli.root / f"{role}.json"
            cli.admin("invite", "--role", role, "-o", invite)
            cli.run("pair", invite, "--profile", profile)
            asyncio.run(session(cli, profile, role))
        asyncio.run(session(cli, cli.profile, "add"))
        asyncio.run(session(cli, cli.profile, "assign"))
        registry = cli.state / "devices.json"
        data = json.loads(registry.read_bytes())
        bare = json.loads(registry.read_bytes())["devices"]["fir"]
        bare["pin"].update(uid="other", ip="127.0.0.2")
        bare.update(layout=None, assignment=None)
        data["devices"]["bare"] = bare
        staged = registry.with_suffix(".tmp")
        staged.write_text(json.dumps(data))
        staged.replace(registry)
        wait_for("mixed rig", lambda: len(cli.remote("status")["targets"]) == 2)
        asyncio.run(session(cli, cli.profile, "mixed"))
        assert json.loads(registry.read_bytes()) == data
        assert s.sessions == 1 and not s.writes and not s.frames
        print(
            "PASS MCP retains mapped targets beside bridge-only devices, no unmapped assignment"
        )
        print(
            "PASS MCP role gates, empty registry, discovery, add, refresh, geometry, approval without playback"
        )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as td:
        os.environ["HOME"] = os.environ["USERPROFILE"] = td
        os.environ["XDG_STATE_HOME"] = str(Path(td) / "xdg")
        exercise(CLI(Path(sys.argv[1]).resolve(), Path(td)))
