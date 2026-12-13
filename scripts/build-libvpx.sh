#!/usr/bin/env bash
# Baut libvpx (nur VP8, statisch) für Android, Linux oder macOS.
#
#   scripts/build-libvpx.sh <ziel> <libvpx-quellen> <prefix>
#
# Ziele: android-arm64, android-x86_64 (braucht ANDROID_NDK_HOME),
#        linux-x86_64 (braucht nasm),
#        macos-arm64, macos-x86_64 (auf einem Mac).
# Ergebnis: <prefix>/lib/libvpx.a und <prefix>/include/vpx/.
set -euo pipefail

target=$1
src=$(cd "$2" && pwd)
prefix=$(mkdir -p "$3" && cd "$3" && pwd)
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT

common=(--prefix="$prefix" --disable-examples --disable-tools --disable-docs
        --disable-unit-tests --disable-webm-io --disable-libyuv --enable-pic
        --disable-shared --enable-static --enable-vp8 --disable-vp9
        --enable-realtime-only --enable-multithread)

case $target in
  android-*)
    : "${ANDROID_NDK_HOME:?ANDROID_NDK_HOME fehlt}"
    api=${ANDROID_API:-24}
    tc=$(echo "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin)
    case $target in
      android-arm64) triple=aarch64-linux-android; vpx_target=arm64-android-gcc ;;
      # Ohne nasm/yasm: generischer C-Code (für den Emulator ausreichend).
      android-x86_64) triple=x86_64-linux-android; vpx_target=generic-gnu ;;
      *) echo "Unbekanntes Ziel $target" >&2; exit 1 ;;
    esac
    export CC="$tc/${triple}${api}-clang" CXX="$tc/${triple}${api}-clang++"
    export AS="$CC" LD="$CC" AR="$tc/llvm-ar" NM="$tc/llvm-nm" STRIP="$tc/llvm-strip" RANLIB="$tc/llvm-ranlib"
    ;;
  linux-x86_64) vpx_target=x86_64-linux-gcc ;;
  macos-arm64) vpx_target=arm64-darwin20-gcc ;;
  macos-x86_64) vpx_target=x86_64-darwin20-gcc ;;
  *) echo "Unbekanntes Ziel $target" >&2; exit 1 ;;
esac

cd "$build"
"$src/configure" --target="$vpx_target" "${common[@]}"
make -j"$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu)"
make install
echo "libvpx für $target in $prefix"
