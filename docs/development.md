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

`crates/core` normalizes coordinates and runs both backends. `crates/studio` renders projects, metrics and previews for both `crates/cli` and `crates/mcp`. CLI also exports files. The [CI workflow](../.github/workflows/ci.yml) runs on Linux, including the MP4 smoke test. Build [the sample modules and transitions](playback.md) first. Then run with Python 3.10+ and FFmpeg:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --release
cargo build --locked --release
python3 tests/smoke.py target/release/meowlights
python3 tests/show.py target/release/meowlights
python3 tests/player.py target/release/meowlights
python3 tests/follow.py target/release/meowlights
python3 tests/library.py target/release/meowlights
uv run --no-project --with mcp==2.0.0 python tests/agent.py target/release/meowlights
uv run --no-project --with mcp==2.0.0 python tests/connected.py target/release/meowlights
```

Single-effect commands: Defaults: 10 s, 30 fps, seed 42. `--seconds` and `--fps` each accept 1–60; hardware limits vary. Maximum 4,096 addresses and 64 MiB raw output. Lua accepts text up to 256 KiB with an 8 MiB VM limit and a 2 million instruction hook for initialization and each full frame. WASM runs in wasmi without host imports, with 8 MiB linear memory and a fuel budget. These are resource limits, not security isolation. Use trusted effects. See [third-party notices](../NOTICE.md).

## Release

For a local kit, install `wasm32-unknown-unknown`, run `cargo build --locked --release` and `python3 scripts/package.py`. To build the full matrix on Linux x86_64 follow the pinned [CI setup](../.github/workflows/ci.yml): Cargo Zigbuild and Zig for macOS and Linux ARM64, Rust’s bundled LLVM linker for the final Mach-O step, MinGW-w64 for Windows, QEMU user mode with an ARM64 glibc sysroot for running the Pi kit. Use a clean checkout and the default Cargo output directory.

```sh
rustup target add wasm32-unknown-unknown aarch64-unknown-linux-gnu aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-gnu
cargo build --locked --release
cargo zigbuild --locked --release --target aarch64-unknown-linux-gnu.2.28
bash scripts/darwin.sh aarch64-apple-darwin
bash scripts/darwin.sh x86_64-apple-darwin
cargo build --locked --release --target x86_64-pc-windows-gnu
python3 tests/package.py
python3 scripts/package.py --all-targets
```

The host compiles the WASM examples once. Packaging checks executable format and architecture for every archive, and runs both Linux kits after unpacking. The ARM64 build targets 64-bit Linux with glibc 2.28+, not 32-bit Raspberry Pi OS. The Docker server image remains Linux x86_64 (`docker build -t meowlights .`).

Push a `vX.Y.Z` tag matching the workspace version at a green CI commit. Publication requires all five binaries, tests on Linux, image smoke checks and lint. The release includes SHA256SUMS. [Native checks](../.github/workflows/native.yml) run separately after successful main and version-tag CI: Windows and macOS runners exercise the actual matching kit and run workspace tests. These checks do not gate publication. A successful cross-build does not certify native execution. Mac builds are not notarized.
