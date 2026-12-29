#!/bin/sh
# Builds a release binary into ~/.local/bin (replacing any older one), then
# restarts the core the planned way so running terminals pick up the new build
# (never handing this shell's environment to a core it has to start).
set -eu
cd "$(dirname "$0")/.."
nice -n 10 cargo build --locked --release
bin="${HC_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$bin"
if [ "$(uname -s)" = Darwin ]; then
  app="target/release/Term Core.app"
  rm -rf "$app"
  sh scripts/mac-bundle target/release/term-core "$app"
  bash scripts/mac-sign "$app"
  "$app/Contents/MacOS/term-core" --hc-install-bundle "$app/Contents/MacOS/term-core" "$bin/term-core"
else
  install -m 755 target/release/term-core "$bin/term-core.new"
  mv -f "$bin/term-core.new" "$bin/term-core"
fi
[ -e "$bin/hc" ] || [ -L "$bin/hc" ] || ln -s term-core "$bin/hc"
sh scripts/restart-core.sh "$bin/term-core"
