#!/usr/bin/env bash
# Linux cross build. Use Zig for C and Rust's LLVM linker for the final Mach-O:
# Zig's own linker crashes on the full release binary with 0.14.1 and 0.15.2.
set -euo pipefail
target=${1:?expected aarch64-apple-darwin or x86_64-apple-darwin}
case "$target" in
  aarch64-apple-darwin|x86_64-apple-darwin) ;;
  *) echo "Unsupported Darwin target: $target" >&2; exit 2 ;;
esac

# Prepare the same text-based system library definitions cargo-zigbuild uses.
# libSystem provides both libc and libm. No Xcode installation or SDK download.
zigdir=$(python3 -c 'import ziglang; print(ziglang.__path__[0])')
version=$(cargo-zigbuild --version)
deps=${XDG_CACHE_HOME:-$HOME/.cache}/cargo-zigbuild/${version#cargo-zigbuild }/deps
mkdir -p "target/$target"
cargo-zigbuild zig cc -- -target "${target%%-*}-macos-none" -x c -c /dev/null -o "target/$target/probe.o"
export SDKROOT="$PWD/target/$target/darwin-sysroot"
lib=$SDKROOT/usr/lib
mkdir -p "$lib"
for name in System c m; do
  ln -sfn "$zigdir/lib/libc/darwin/libSystem.tbd" "$lib/lib$name.tbd"
done
for name in iconv charset charset.1; do
  test -s "$deps/lib$name.tbd"
  ln -sfn "$deps/lib$name.tbd" "$lib/lib$name.tbd"
done
cargo-zigbuild rustc -p meowlights-cli --release --locked --target "$target" -- \
  -C linker=rust-lld -C linker-flavor=ld64.lld -L native="$lib"
