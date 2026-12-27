# MeowLights 🐾

**Made by agents, for agents. Supervised by cats.**

**English** · [Русский](README.ru.md) · [Releases](https://github.com/khmm12/meowlights/releases) · [MIT](LICENSE)

> “Make gold fireflies climb the tree. Leave a little light behind them, and let the last one wake up the star.”

Give that brief to your coding agent, or write the effect yourself. MeowLights turns Lua or Rust/WASM into a light show for mapped RGBW lights. A wave can circle a tree or cross a curtain: the effect knows where each LED is, not how you hung the wire.

![A preview of amber fireflies rising through a virtual tree](docs/fireflies.gif)

*[Fireflies](effects/fireflies.lua) on the included virtual spruce. No hardware, server or AI subscription needed to render it.*

## Install and try it

Download the [native kit](https://github.com/khmm12/meowlights/releases/latest) for Linux (x86_64 or ARM64), macOS (Apple Silicon or Intel) or Windows (x86_64). Unpack it, open a terminal in the folder and run:

```sh
./meowlights inspect
./meowlights project examples/winter.meow.json --sheet winter.jpg
```

Open `winter.jpg` to see eight moments from the show. For a 12-second video, install FFmpeg with libx264 and run:

```sh
./meowlights project examples/winter.meow.json --preview winter.mp4
```

Windows: use `.\meowlights.exe`. Prefer source? [Build the CLI](docs/development.md). [Run a private server](docs/server.md) for one device or synchronize several with [Relay](examples/rig.json).

## Make it yours

- **Mix your own transitions** — [edit the YAML playlist](docs/config.md) and try `./meowlights config render --config meowlights.yaml --playlist winter --preview gold.mp4`. Watch a gold wave sweep down the tree at 10 seconds.
- **Find your lights** — `./meowlights device discover` lists compatible Twinkly controllers without a login. [Assign a playlist without an agent](docs/server.md#find-lights-and-assign-a-playlist-09) or let a paired operator do it from another computer.
- **Ask an agent** — [connect over MCP](docs/agents.md) or give it the [authoring skill](skills/meowlights/SKILL.md) and a copy of [Winter](examples/winter.meow.json). Try: *“Keep the snow, replace the red scene with a meteor shower and show me the loop before publishing.”*
- **Write an effect** — [start with Lua or compile Rust to WASM](docs/effects.md).
- **Play it** — [map your lights, mix a playlist, stream or save movies](docs/playback.md). Device access is opt-in. Twinkly support is experimental and independent of the manufacturer.