#!/usr/bin/env bash
# Baut libremvia.so für die Android-App (arm64-v8a, x86_64) und legt sie
# unter android/app/src/main/jniLibs/ ab.
#
#   ANDROID_NDK_HOME=… VPX_ANDROID=<Verzeichnis mit arm64-v8a/ und x86_64/> \
#     scripts/build-android-libs.sh [release|debug] [ABI …]
#
# VPX_ANDROID enthält libvpx je ABI (siehe scripts/build-libvpx.sh).
set -euo pipefail

profile=${1:-release}
shift || true
abis=("$@")
[ ${#abis[@]} -eq 0 ] && abis=(arm64-v8a x86_64)

: "${ANDROID_NDK_HOME:?ANDROID_NDK_HOME fehlt}"
: "${VPX_ANDROID:?VPX_ANDROID fehlt}"
api=${ANDROID_API:-24}
root=$(cd "$(dirname "$0")/.." && pwd)
tc=$(echo "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*)
flag=$([ "$profile" = release ] && echo --release || true)

for abi in "${abis[@]}"; do
  case $abi in
    arm64-v8a) target=aarch64-linux-android ;;
    x86_64) target=x86_64-linux-android ;;
    *) echo "Unbekannte ABI $abi" >&2; exit 1 ;;
  esac
  var=${target//-/_}
  VAR=${var^^}
  vpx="$VPX_ANDROID/$abi"
  export "CC_$var=$tc/bin/$target$api-clang"
  export "CXX_$var=$tc/bin/$target$api-clang++"
  export "AR_$var=$tc/bin/llvm-ar"
  export "CARGO_TARGET_${VAR}_LINKER=$tc/bin/$target$api-clang"
  export "BINDGEN_EXTRA_CLANG_ARGS_$var=--sysroot=$tc/sysroot --target=$target$api"
  export VPX_LIB_DIR="$vpx/lib" VPX_INCLUDE_DIR="$vpx/include" VPX_VERSION=1.15.0 VPX_STATIC=1
  (cd "$root" && cargo build $flag --target "$target" -p remvia-android)
  out="$root/android/app/src/main/jniLibs/$abi"
  mkdir -p "$out"
  cp "$root/target/$target/$profile/libremvia.so" "$out/libremvia.so"
  "$tc/bin/llvm-strip" --strip-unneeded "$out/libremvia.so"
  echo "→ $out/libremvia.so ($(du -h "$out/libremvia.so" | cut -f1))"
done
