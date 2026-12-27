# MeowLights 🐾

**Made by agents, for agents. Supervised by cats.**

[English](README.md) · **Русский** · [Релизы](https://github.com/khmm12/meowlights/releases) · [MIT](LICENSE)

> «Пусть по ёлке взлетают золотые светлячки. За каждым остаётся тёплый след, а последний зажигает звезду на макушке».

Так можно поставить задачу агенту. А можно написать эффект самому на Lua или Rust/WASM. MeowLights превратит его в световое шоу для RGBW-гирлянды. Одна и та же волна обогнёт ёлку или пробежит по шторе: эффекту нужны координаты огоньков, а не порядок диодов на проводе.

![Янтарные светлячки взлетают по виртуальной ели](docs/fireflies.gif)

*[«Светлячки»](effects/fireflies.lua) на виртуальной ели из комплекта. Для превью не нужны настоящая гирлянда, сервер или подписка на ИИ.*

## Установить и попробовать

Скачай [сборку](https://github.com/khmm12/meowlights/releases/latest) для Linux (x86_64 или ARM64), macOS (Apple Silicon или Intel) или Windows (x86_64). Распакуй архив, открой терминал в этой папке и выполни:

```sh
./meowlights inspect
./meowlights project examples/winter.meow.json --sheet winter.jpg
```

Открой `winter.jpg` — на нём восемь кадров из шоу. Хочешь посмотреть все 12 секунд в движении? Установи FFmpeg с libx264 и выполни:

```sh
./meowlights project examples/winter.meow.json --preview winter.mp4
```

На Windows используй `.\meowlights.exe`. Можно [собрать CLI из исходников](docs/development.ru.md) или [запустить приватный сервер](docs/server.ru.md) для одной гирлянды или синхронизировать несколько, как в [«Эстафете»](examples/rig.json).

## Что попробовать дальше

- **Сделать свой переход** — [открой YAML-плейлист](docs/config.ru.md) и запусти `./meowlights config render --config meowlights.yaml --playlist winter --preview gold.mp4`. На десятой секунде с макушки спустится золотая волна.
- **Найти гирлянду** — `./meowlights device discover` покажет совместимые Twinkly без авторизации. [Назначь плейлист без агента](docs/server.ru.md#найти-гирлянду-и-назначить-плейлист-09) или сделай это с другого компьютера через сервер.
- **Попросить агента** — [подключи MCP](docs/agents.ru.md) или дай агенту [инструкцию](skills/meowlights/SKILL.md) и копию [«Зимы»](examples/winter.meow.json). Например: *«Оставь снег, замени красную сцену на звездопад и покажи петлю до публикации».*
- **Написать эффект** — [начни с Lua или собери WASM на Rust](docs/effects.ru.md).
- **Зажечь огни** — [карты, плейлисты, трансляция и запись в память](docs/playback.ru.md). Доступ к устройству включается явно. Поддержка Twinkly экспериментальная. Проект не связан с производителем.