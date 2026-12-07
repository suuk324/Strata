#!/bin/sh
set -eu

output="${DERIVED_FILE_DIR:?}/StrataShare"
mkdir -p "$output"
cd "${SRCROOT:?}/native-assist"
export CARGO_TARGET_DIR="$output/cargo"

set --
for arch in $ARCHS; do
    case "${PLATFORM_NAME:?}:$arch" in
        iphoneos:arm64) target=aarch64-apple-ios ;;
        iphonesimulator:arm64) target=aarch64-apple-ios-sim ;;
        iphonesimulator:x86_64) target=x86_64-apple-ios ;;
        *) echo "Unsupported Strata sharing architecture: $PLATFORM_NAME $arch" >&2; exit 1 ;;
    esac
    cargo build --locked --release --target "$target"
    set -- "$@" "$CARGO_TARGET_DIR/$target/release/libstrata_apple_assist.a"
done

if [ "$#" -eq 1 ]; then
    cp "$1" "$output/libstrata_apple_assist.a"
else
    lipo -create "$@" -output "$output/libstrata_apple_assist.a"
fi
