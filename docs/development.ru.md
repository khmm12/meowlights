[← MeowLights](../README.ru.md) · [English](development.md)

# Первое превью

Из корня репозитория запусти команды ниже. Понадобятся актуальная стабильная версия Rust, Cargo, компилятор C, CMake и FFmpeg с libx264. Lua 5.4 встроена в исполняемый файл. Системная Lua, Python и настоящая гирлянда для этого примера не нужны. При первой сборке Cargo скачает зависимости.

```sh
cargo build --release --locked
./target/release/meowlights inspect
./target/release/meowlights preview effects/fireflies.lua -o fireflies.mp4
```

В готовой сборке пропусти первую команду и замени `./target/release/meowlights` на `./meowlights`. Для каждого результата выбирай новое имя. FFmpeg нужен только для MP4.

## Разработка и ограничения

`crates/core` нормализует координаты и запускает оба движка. `crates/studio` рендерит проекты, метрики и превью для `crates/cli` и `crates/mcp`. CLI также экспортирует файлы. [CI](../.github/workflows/ci.yml) запускает тесты на Linux, macOS и Windows, а на Linux дополнительно проверяет создание MP4. Сначала собери примеры эффектов и переходов [по инструкции](playback.ru.md). Далее понадобятся Python 3.10+ и FFmpeg:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --release
cargo build --locked --release
python3 tests/smoke.py target/release/meowlights
python3 tests/show.py target/release/meowlights
python3 tests/player.py target/release/meowlights
python3 tests/library.py target/release/meowlights
uv run --no-project --with mcp==2.0.0 python tests/agent.py target/release/meowlights
uv run --no-project --with mcp==2.0.0 python tests/connected.py target/release/meowlights
```

Для одиночного эффекта: По умолчанию 10 с, 30 кадров/с, seed 42. `--seconds` и `--fps` принимают целые числа от 1 до 60; возможности контроллеров различаются. До 4096 адресов и 64 МиБ сырых кадров. Для Lua: текст до 256 КиБ, 8 МиБ памяти VM, ограничение в 2 млн инструкций на инициализацию и отдельно на каждый полный кадр. WASM исполняется в wasmi без импортов хоста, с 8 МиБ линейной памяти и лимитом вычислений. Это ограничения ресурсов, не полная изоляция. Используй проверенные эффекты. [Уведомления о сторонних компонентах](../NOTICE.md).

## Релиз

На проверенный коммит поставь тег `vX.Y.Z` с версией workspace и отправь его в GitHub. CI соберёт архивы, запустит примеры после распаковки и проверит Linux-образ перед публикацией сборок, SHA256SUMS и тегов GHCR. Для локальной упаковки: `rustup target add wasm32-unknown-unknown`, `cargo build --locked --release`, `python3 scripts/package.py`. На Linux x86_64 после сборки бинарника выполни `docker build -t meowlights .`.
