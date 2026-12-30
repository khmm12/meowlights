[← MeowLights](../README.md) · [Русский](development.ru.md)

# First preview

From the repository root, use current stable Rust, Cargo, a C compiler, CMake and FFmpeg with libx264. Lua 5.4 builds into the executable. No system Lua, Python or hardware is required for this example. Cargo downloads dependencies on the first build.

```sh
cargo build --release --locked
./target/release/meowlights inspect
./target/release/meowlights preview effects/fireflies.lua -o fireflies.mp4
```

In the binary kit, use `./meowlights` instead of `./target/release/meowlights` and skip the build. Use a fresh output name each time. Only MP4 output needs FFmpeg.

## Workspace map

`crates/cli` builds the single `meowlights` binary. Follow `server run` from `crates/cli/src/server.rs` to `crates/server/src/startup.rs` (HTTP(S) listener and workers), then `http.rs` (routes and authorization). Inside `server`, `managed` applies configuration changes and `sessions` owns playback on each output. `twinkly` implements controller I/O.

- `protocol` defines shared requests and roles. `client` calls the private API over HTTP(S). Both `cli` and `mcp` use it; MCP does not link the server or controller driver.
- `config` reads, validates and edits YAML offline. It compiles playlists into portable `studio` projects. `studio` also provides rendering and previews for CLI and MCP.
- `player` computes the timeline and blends scenes without controlling hardware. `core` handles geometry and the Lua/WASM runtimes. `sdk` is the Rust interface for guest modules.

[XLED Bridge for the built-in Twinkly integration](xled-bridge.md).

## Development and limits

The [CI workflow](../.github/workflows/ci.yml) runs on Linux, including the MP4 smoke test. Build [the sample modules and transitions](playback.md) first. Then run with Python 3.10+ and FFmpeg:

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

Single-effect commands: Defaults: 10 s, 30 fps, seed 42. `--seconds` and `--fps` each accept 1–60; hardware limits vary. Maximum 4,096 addresses and 64 MiB raw output. Lua accepts text up to 256 KiB with an 8 MiB VM limit and a 2 million instruction hook for initialization and each full frame. WASM runs in wasmi without host imports, with 8 MiB linear memory and a fuel budget. These are resource limits, not security isolation. Use trusted effects. See [third-party notices](../NOTICE.md).

## Release

For a local kit, install `wasm32-unknown-unknown`, run `cargo build --locked --release` and `python3 scripts/package.py`. To build the full matrix on Linux x86_64 follow the pinned [CI setup](../.github/workflows/ci.yml): Cargo Zigbuild and Zig for macOS and Linux ARM64, Rust’s bundled LLVM linker for the final Mach-O step, MinGW-w64 for Windows, QEMU user mode with an ARM64 glibc sysroot for running the Pi kit. Use a clean checkout and the default Cargo output directory.

```sh
rustup target add wasm32-unknown-unknown
export KIT_VERSION=$(python3 scripts/package.py --version)
goreleaser release --snapshot --clean
(cd dist && sha256sum -c SHA256SUMS)
python3 tests/package.py
```

[GoReleaser](../.goreleaser.yaml) v2.20.7 cleans `dist/`, builds the WASM examples once and packages the five Rust binaries. The tests compare the unpacked files with the build outputs and run both Linux kits. ARM64 requires 64-bit Linux with glibc 2.28+, not 32-bit Raspberry Pi OS.

[Buildx](../.github/workflows/release.yml) uses the tested Linux kits and checks Winter on AMD64 and ARM64. Only a version tag publishes to GHCR and GitHub Releases. `SHA256SUMS` covers the five kits; GitHub lists the OCI archive’s SHA-256 on the release page.

Branches and pull requests run lint, documentation and architecture checks and Linux workspace tests. On `main`, version tags and manual CI runs, Windows and macOS workspace tests start alongside Linux and cross-compilation. On a push to `main`, the cross build only runs on a cache miss. CI caches Rust dependencies per job, OS, architecture and compiler, plus pip downloads and Zig’s global cache. Tags read caches from `main` and never write them.

Use **CI → Run workflow** on a branch to rehearse packaging without publishing. Manual runs and version tags always rebuild all five kits, verify them and run integration tests from the Linux archive. [Native checks](../.github/workflows/native.yml) exercise the Windows and macOS archives from that run, not locally built binaries. Mac builds are not notarized.

To publish, push a `vX.Y.Z` tag matching the workspace version at a green CI commit. Publication requires quality checks, all three workspace test jobs, kit verification, integration tests and image smoke tests. Native archive checks still run in parallel with publication.
