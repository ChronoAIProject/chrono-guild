#!/bin/sh
set -eu
cd "$(dirname "$0")"
root=$(cd ../../../.. && pwd)
work=$root/target/guests
mkdir -p "$work"
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) platform=aarch64-macos; sha=39f3dc5e79c22088ce878edc821dedb4ca5a1cd9f5ef915e9b3cc3053e8faefa ;;
  Linux-x86_64) platform=x86_64-linux; sha=24aeeec8af16c381934a6cd7d95c807a8cb2cf7df9fa40d359aa884195c4716c ;;
  *) echo "Use arm64 macOS or x86_64 Linux" >&2; exit 1 ;;
esac
fetch() {
    test -f "$work/$1" || curl --proto '=https' -fsSL --retry 3 "$2" -o "$work/$1"
    printf '%s  %s\n' "$3" "$work/$1" | shasum -a 256 -c -
    tar -xf "$work/$1" -C "$work"
}
zig=zig-$platform-0.14.1
fetch "$zig.tar.xz" "https://ziglang.org/download/0.14.1/$zig.tar.xz" "$sha"
fetch quickjs.tar.xz https://bellard.org/quickjs/quickjs-2026-06-04.tar.xz \
    b376e839b322978313d929fd20663b11ba58b75df5a46c126dd19ea2fa70ad2a
qjs=$work/quickjs-2026-06-04
patch -s -d "$qjs" -p0 <quickjs.patch
export ZIG_GLOBAL_CACHE_DIR=$work/zig-cache
"$work/$zig/zig" cc -target wasm32-wasi -mexec-model=reactor -O3 -DNDEBUG -fwrapv \
    -D_GNU_SOURCE '-DCONFIG_VERSION="2026-06-04"' -I"$qjs" -Wno-incompatible-pointer-types-discards-qualifiers \
    guest.c "$qjs"/cutils.c "$qjs"/libregexp.c "$qjs"/libunicode.c "$qjs"/dtoa.c \
    -Wl,-z,stack-size=524288 -Wl,--max-memory=67108864 -Wl,--strip-all \
    -Wl,--export=buffer -Wl,--export=init -Wl,--export=evaluate -Wl,--export=answer -Wl,--export=poll \
    -o ../quickjs.wasm
python3 ../meter.py ../quickjs.wasm ../quickjs.wasm
chmod 644 ../quickjs.wasm
