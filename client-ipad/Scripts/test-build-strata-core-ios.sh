#!/bin/sh
set -eu

scripts=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
test_dir=$(mktemp -d)
trap 'rm -rf -- "$test_dir"' 0
mkdir -p "$test_dir/bin" "$test_dir/client-ipad/Scripts"
cp "$scripts/build-strata-core-ios.sh" "$test_dir/client-ipad/Scripts/"
build="$test_dir/client-ipad/Scripts/build-strata-core-ios.sh"
libs="$test_dir/client-ipad/Libs"

cat > "$test_dir/bin/cargo" <<'CARGO'
#!/bin/sh
set -eu
test "$IPHONEOS_DEPLOYMENT_TARGET" = 16.0
test "$1 $2 $4 $6 $7 $8 $9 ${10}" = "build --manifest-path --target-dir --locked --release -p strata-core-ffi --target"
target=${11}
case "$target:$SDKROOT" in
    aarch64-apple-ios:iphoneos|aarch64-apple-ios-sim:iphonesimulator|x86_64-apple-ios:iphonesimulator) ;;
    *) exit 2 ;;
esac
mkdir -p "$5/$target/release"
echo "$target" > "$5/$target/release/libstrata_core_ffi.a"
CARGO

cat > "$test_dir/bin/xcrun" <<'XCRUN'
#!/bin/sh
set -eu
if [ "$1" = --sdk ]; then
    test "$3" = --show-sdk-path
    echo "$2"
else
    test "$1 $2 $5" = "lipo -create -output"
    cat "$3" "$4" > "$6"
fi
XCRUN

chmod +x "$test_dir/bin/cargo" "$test_dir/bin/xcrun"
export PATH="$test_dir/bin:$PATH"

sh "$build" --help >/dev/null
status=0
sh "$build" invalid 2>/dev/null || status=$?
test "$status" -eq 2

sh "$build" iphoneos
test "$(cat "$libs/iphoneos/libstrata_core_ffi.a")" = aarch64-apple-ios
test ! -d "$libs/iphonesimulator"

sh "$build" iphonesimulator
printf '%s\n' aarch64-apple-ios-sim x86_64-apple-ios | cmp - "$libs/iphonesimulator/libstrata_core_ffi.a"
sh "$build" all
test "$(cat "$libs/iphoneos/libstrata_core_ffi.a")" = aarch64-apple-ios
printf '%s\n' aarch64-apple-ios-sim x86_64-apple-ios | cmp - "$libs/iphonesimulator/libstrata_core_ffi.a"
echo "PASS Strata iOS archive targets, options and output paths"
