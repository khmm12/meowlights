[← MeowLights](../README.ru.md) · [English](development.md)

# Первое превью

Из корня репозитория запусти команды ниже. Понадобятся актуальная стабильная версия Rust, Cargo, компилятор C, CMake и FFmpeg с libx264. Lua 5.4 встроена в исполняемый файл. Системная Lua, Python и настоящая гирлянда для этого примера не нужны. При первой сборке Cargo скачает зависимости.

```sh
cargo build --release --locked
./target/release/meowlights inspect
./target/release/meowlights preview effects/fireflies.lua -o fireflies.mp4
```

В готовой сборке пропусти первую команду и замени `./target/release/meowlights` на `./meowlights`. Для каждого результата выбирай новое имя. FFmpeg нужен только для MP4.

## Как устроен проект

`crates/cli` собирает единственный бинарник `meowlights`. Путь команды `server run`: `crates/cli/src/server.rs` → `crates/server/src/startup.rs` (запуск HTTP(S) и фоновых задач) → `http.rs` (маршруты и проверка прав). Внутри `server` модуль `managed` применяет изменения конфигурации, а `sessions` управляет сеансами на каждом выходе. С контроллерами общается `twinkly`.

- `protocol` описывает общие запросы и роли. `client` вызывает приватный API по HTTP(S). Его используют и `cli`, и `mcp`. Самому MCP не нужны серверный код и драйвер гирлянды.
- `config` читает, проверяет и правит YAML без сети, превращает плейлисты в переносимые проекты `studio`. В `studio` также живут общий для CLI и MCP рендер и превью.
- `player` рассчитывает время и смешивает сцены без доступа к устройствам. `core` отвечает за геометрию и исполнение Lua/WASM, `sdk` — за интерфейс для авторов модулей на Rust.

[XLED Bridge для штатной интеграции Twinkly](xled-bridge.ru.md).

## Разработка и ограничения

[CI](../.github/workflows/ci.yml) запускает тесты на Linux, включая создание MP4. Сначала собери примеры эффектов и переходов [по инструкции](playback.ru.md). Далее понадобятся Python 3.10+ и FFmpeg:

```sh
python3 scripts/check_architecture.py
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --release
cargo build --locked --release
python3 tests/smoke.py target/release/meowlights
python3 tests/show.py target/release/meowlights
python3 tests/player.py target/release/meowlights
python3 tests/follow.py target/release/meowlights
uv run --no-project --python 3.13 --with ttls==1.11.1 python tests/xled.py target/release/meowlights
unshare -Urn sh -ec 'ip link set lo up; python3 tests/transport.py target/release/meowlights'
python3 tests/library.py target/release/meowlights
uv run --no-project --with mcp==2.0.0 python tests/agent.py target/release/meowlights
uv run --no-project --with mcp==2.0.0 python tests/connected.py target/release/meowlights
```

Для одиночного эффекта: По умолчанию 10 с, 30 кадров/с, seed 42. `--seconds` и `--fps` принимают целые числа от 1 до 60; возможности контроллеров различаются. До 4096 адресов и 64 МиБ сырых кадров. Для Lua: текст до 256 КиБ, 8 МиБ памяти VM, ограничение в 2 млн инструкций на инициализацию и отдельно на каждый полный кадр. WASM исполняется в wasmi без импортов хоста, с 8 МиБ линейной памяти и лимитом вычислений. Это ограничения ресурсов, не полная изоляция. Используй проверенные эффекты. [Уведомления о сторонних компонентах](../NOTICE.md).

## Релиз

Для локального архива установи `wasm32-unknown-unknown`, запусти `cargo build --locked --release` и `python3 scripts/package.py`. Для всех пяти сборок на Linux x86_64 повтори [настройку CI](../.github/workflows/ci.yml): Cargo Zigbuild и Zig для macOS и Linux ARM64, линкер LLVM из Rust для финальной сборки Mach-O, MinGW-w64 для Windows, QEMU user и системные библиотеки ARM64 для проверки сборки под Raspberry Pi. Нужны чистая рабочая копия и стандартный каталог сборки Cargo.

```sh
rustup target add wasm32-unknown-unknown
export KIT_VERSION=$(python3 scripts/package.py --version)
goreleaser release --snapshot --clean
(cd dist && sha256sum -c SHA256SUMS)
python3 tests/package.py
```

[GoReleaser](../.goreleaser.yaml) v2.20.7 очищает `dist/`, один раз собирает примеры WASM и упаковывает пять бинарников Rust. Тесты сверяют содержимое архивов с результатами сборки и запускают обе Linux-версии. ARM64 рассчитан на 64-битный Linux с glibc 2.28+, не на 32-битную Raspberry Pi OS.

[Buildx](../.github/workflows/release.yml) берёт бинарники из проверенных Linux-архивов и запускает «Зиму» на AMD64 и ARM64. Только тег версии публикует образ в GHCR и файлы на GitHub. `SHA256SUMS` покрывает пять комплектов, а SHA-256 архива OCI указан на странице релиза.

На ветках и в PR запускаются линтеры, проверка документации и архитектуры и тесты Rust на Linux. На `main`, тегах версий и при ручном запуске CI тесты workspace на Windows и macOS стартуют параллельно с Linux и кросс-компиляцией. При пуше в `main` кросс-сборка запускается только при отсутствии точного совпадения в кэше. CI кэширует зависимости Rust отдельно по задаче, ОС, архитектуре и компилятору, а также загрузки pip и глобальный кэш Zig. Теги читают кэши `main`, но не записывают свои.

Для проверки упаковки без публикации выбери ветку в **CI → Run workflow**. При ручном запуске и на тегах версий CI всегда собирает все пять комплектов заново, проверяет их и запускает интеграционные тесты из Linux-архива. [Нативные проверки](../.github/workflows/native.yml) запускают архивы Windows и macOS из того же прогона, а не локальные сборки. Сборки для Mac без нотарификации Apple.

Чтобы выпустить версию, отправь тег `vX.Y.Z`, совпадающий с версией workspace, на коммит с зелёным CI. Для публикации нужны проверки качества, тесты workspace на трёх ОС, проверка комплектов, интеграционные тесты и проверка образа. Нативные проверки архивов по-прежнему идут параллельно с публикацией.
