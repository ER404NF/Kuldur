#!/bin/bash
# Steps of the Mac check: fill an old install, open the app, see what was kept.
set -euxo pipefail
app=/Applications/Kuldur.app
old="$app/Contents/Resources"
case "$1" in
  fill)
    mkdir -p "$old/data/chats" "$old/workspace/site"
    echo keep > "$old/data/chats/marker.txt"
    echo page > "$old/workspace/site/index.html"
    printf 'folders:\n  - path: %s/workspace\n    write: ask\n' "$old" > "$old/config/permissions.yaml"
    ;;
  open)
    pkill -x kuldur || true
    sleep 1
    open "$app" --stdout "$PWD/app.log" --stderr "$PWD/app.log"
    for _ in $(seq 30); do curl -fs http://127.0.0.1:8765/api/health && break; sleep 1; done
    curl -fsS http://127.0.0.1:8765/api/info
    curl -fsS http://127.0.0.1:8765/api/permissions | tee permissions.json
    grep -q "$HOME/KuldurData/workspace" permissions.json
    if grep -q "Kuldur.app" permissions.json; then exit 1; fi
    ;;
  window)
    # The page is shown by the app itself, and no browser was started.
    for _ in $(seq 20); do grep -q "Kuldur window: ready" app.log && break; sleep 1; done
    cat app.log
    grep -q "Kuldur window: ready" app.log
    sleep 4
    screencapture -x "$2.png"
    # Full program names; the page keeps a connection open while it is shown.
    lsof +c 0 -nP -iTCP:8765 -sTCP:ESTABLISHED | tee connections.txt
    grep -i webkit connections.txt
    if pgrep -fl "app-profile"; then exit 1; fi
    ;;
  kept)
    test -f ~/KuldurData/.ready
    grep -q keep ~/KuldurData/data/chats/marker.txt
    grep -q page ~/KuldurData/workspace/site/index.html
    test -x ~/KuldurData/tools/whisper/whisper-cli
    test "$(stat -f %Su ~/KuldurData/data)" = "$(whoami)"
    ;;
esac
