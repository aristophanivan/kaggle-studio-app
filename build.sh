#!/bin/zsh
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
APP_DIR="$ROOT_DIR/build/Kaggle Studio.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

cd "$ROOT_DIR"
cargo build --release --workspace

rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"
cp "$ROOT_DIR/assets/Info.plist" "$CONTENTS_DIR/Info.plist"
cp "$ROOT_DIR/target/release/KaggleStudio" "$MACOS_DIR/KaggleStudio"
chmod +x "$MACOS_DIR/KaggleStudio"

cp "$ROOT_DIR/target/release/kag" "$RESOURCES_DIR/kaggle-studio"
chmod +x "$RESOURCES_DIR/kaggle-studio"

if [[ -f "$ROOT_DIR/assets/make_icon.swift" ]]; then
  swift "$ROOT_DIR/assets/make_icon.swift" "$RESOURCES_DIR/AppIcon.icns"
fi

codesign --force --deep --sign - "$APP_DIR"
echo "Built: $APP_DIR"
echo "Built CLI: $ROOT_DIR/target/release/kag"
