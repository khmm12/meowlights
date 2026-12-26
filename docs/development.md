[← MeowLights](../README.md) · [Русский](development.ru.md)

# First preview

From the repository root, use current stable Rust, Cargo, a C compiler, CMake and FFmpeg with libx264. Lua 5.4 builds into the executable. No system Lua, Python or hardware is required for this example. Cargo downloads dependencies on the first build.

```sh
cargo build --release --locked
./target/release/meowlights inspect
./target/release/meowlights preview effects/fireflies.lua -o fireflies.mp4
```

In the binary kit, use `./meowlights` instead of `./target/release/meowlights` and skip the build. Use a fresh output name each time. Only MP4 output needs FFmpeg.

## Development and limits

`crates/core` normalizes coordinates and runs both backends. `crates/studio` renders projects, metrics and previews for both `crates/cli` and `crates/mcp`. CLI also exports files. The [CI workflow](../.github/workflows/ci.yml) tests Linux, macOS and Windows; Linux also runs the MP4 smoke test. Build [the sample modules and transitions](playback.md) first. Then run with Python 3.10+ and FFmpeg:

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

Single-effect commands: Defaults: 10 s, 30 fps, seed 42. `--seconds` and `--fps` each accept 1–60; hardware limits vary. Maximum 4,096 addresses and 64 MiB raw output. Lua accepts text up to 256 KiB with an 8 MiB VM limit and a 2 million instruction hook for initialization and each full frame. WASM runs in wasmi without host imports, with 8 MiB linear memory and a fuel budget. These are resource limits, not security isolation. Use trusted effects. See [third-party notices](../NOTICE.md).

## Release

From a tested commit, push a `vX.Y.Z` tag matching the workspace version. CI builds each native kit, runs the extracted examples and tests the Linux image before publishing archives, SHA256SUMS and GHCR tags. To package locally run `rustup target add wasm32-unknown-unknown`, `cargo build --locked --release`, `python3 scripts/package.py`. Build the runtime image with `docker build -t meowlights .` after a Linux x86_64 release build.
