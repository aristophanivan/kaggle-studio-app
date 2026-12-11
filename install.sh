#!/bin/zsh
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
"$ROOT_DIR/build.sh"

osascript -e 'tell application "Kaggle Studio" to quit' 2>/dev/null || true
sleep 1
pkill -x KaggleStudio 2>/dev/null || true

rm -rf "/Applications/Kaggle Studio.app"
cp -R "$ROOT_DIR/build/Kaggle Studio.app" "/Applications/Kaggle Studio.app"

mkdir -p "$HOME/.local/bin"
ln -sf "/Applications/Kaggle Studio.app/Contents/Resources/kaggle-studio" "$HOME/.local/bin/kag"
ln -sf "$HOME/.local/bin/kag" "$HOME/.local/bin/kaggle-studio"

/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "/Applications/Kaggle Studio.app"

echo "Installed /Applications/Kaggle Studio.app"
echo "Linked CLI: $HOME/.local/bin/kag and $HOME/.local/bin/kaggle-studio"
echo "Start background monitor: open -g -a '/Applications/Kaggle Studio.app' --args --background"
