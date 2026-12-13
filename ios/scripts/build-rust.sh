#!/bin/bash
# Builds the FilmCraft engine (apps/filmcraft-ios) as a static library for Xcode.
# Run by the Xcode pre-build phase; also works by hand: CONFIGURATION=Release PLATFORM_NAME=iphoneos ios/scripts/build-rust.sh
set -euo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
# Xcode's SDKROOT points cargo's build scripts at the iOS SDK; they need the Mac's.
unset SDKROOT
export IPHONEOS_DEPLOYMENT_TARGET=26.0
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
case "${PLATFORM_NAME:-iphoneos}" in
  iphonesimulator) TARGET=aarch64-apple-ios-sim ;;
  *) TARGET=aarch64-apple-ios ;;
esac
if [ "${CONFIGURATION:-Debug}" = "Release" ]; then PROFILE=release; FLAG=--release; else PROFILE=debug; FLAG=; fi
rustup target add "$TARGET" >/dev/null
cd "$ROOT"
cargo build -p filmcraft-ios --lib --target "$TARGET" $FLAG
OUT="$ROOT/ios/build/rust/$TARGET/$PROFILE"
mkdir -p "$OUT"
cp "$ROOT/target/$TARGET/$PROFILE/libfilmcraft_ios.a" "$OUT/"
