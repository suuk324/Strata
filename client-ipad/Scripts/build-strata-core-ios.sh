#!/bin/sh
set -eu

usage() {
    echo "Usage: $0 [iphoneos|iphonesimulator|all]"
}

case "${1:-all}" in
    iphoneos|iphonesimulator|all) platform="${1:-all}" ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
esac
[ "$#" -le 1 ] || { usage >&2; exit 2; }

client_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
manifest="$client_dir/../host-windows/Cargo.toml"
build_dir="$client_dir/build/strata-core"
export IPHONEOS_DEPLOYMENT_TARGET=16.0

build_target() {
    SDKROOT=$(xcrun --sdk "$1" --show-sdk-path) \
        cargo build --manifest-path "$manifest" --target-dir "$build_dir" \
            --locked --release -p strata-core-ffi --target "$2"
}

if [ "$platform" != iphonesimulator ]; then
    build_target iphoneos aarch64-apple-ios
    mkdir -p "$client_dir/Libs/iphoneos"
    cp "$build_dir/aarch64-apple-ios/release/libstrata_core_ffi.a" "$client_dir/Libs/iphoneos/"
fi

if [ "$platform" != iphoneos ]; then
    build_target iphonesimulator aarch64-apple-ios-sim
    build_target iphonesimulator x86_64-apple-ios
    mkdir -p "$client_dir/Libs/iphonesimulator"
    xcrun lipo -create \
        "$build_dir/aarch64-apple-ios-sim/release/libstrata_core_ffi.a" \
        "$build_dir/x86_64-apple-ios/release/libstrata_core_ffi.a" \
        -output "$client_dir/Libs/iphonesimulator/libstrata_core_ffi.a"
fi