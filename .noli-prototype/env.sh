# Source before every build or run of the prototype.
export DO_NOT_TRACK=1
export T3CODE_TELEMETRY_ENABLED=false
export PKG_CONFIG_PATH="$HOME/.cache/noli-t3-prototype/libsecret-dev/pc${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
# The agent harness points XDG_* inside ~/.local/share/codes.noli. Prototype processes
# must not write there, so they get their own XDG tree.
export XDG_DATA_HOME="$HOME/.cache/noli-t3-prototype/xdg/data"
export XDG_CACHE_HOME="$HOME/.cache/noli-t3-prototype/xdg/cache"
export XDG_CONFIG_HOME="$HOME/.cache/noli-t3-prototype/xdg/config"
export XDG_STATE_HOME="$HOME/.cache/noli-t3-prototype/xdg/state"
export XDG_RUNTIME_DIR="$HOME/.cache/noli-t3-prototype/xdg/run"
unset BUN_INSTALL BUN_INSTALL_CACHE_DIR
export PLAYWRIGHT_BROWSERS_PATH="$HOME/.cache/ms-playwright"
# Promotions and upstream rehearsals take this lock in turn (promote.mjs, scripts/upstream-sync.ts).
export NOLI_HEAVY_LOCK="$HOME/.cache/noli-t3-prototype/heavy.lock"
# Go for Mesh Core work, installed under the cache (go.mod's version), never system-wide.
export PATH="$HOME/.cache/noli-t3-prototype/tools/go/bin:$PATH"
export GOPATH="$HOME/.cache/noli-t3-prototype/gopath"
export GOTOOLCHAIN=local
