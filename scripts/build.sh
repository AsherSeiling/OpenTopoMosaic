#!/bin/bash
# Build a whole state (or any blocks.py area) with a live progress bar, then open the result.
#
#   scripts/build.sh --state Tennessee --name tn50s --template configs/tn_1950s.toml [blocks.py options]
#
# Builds the release binary if needed, runs scripts/blocks.py in the background (all output in
# <work>/<name>_build.out, log in <work>/<name>_blocks.log), shows scripts/progress.py in the
# foreground and opens <work>/<name> in Finder when it finishes. Any other option (--work,
# --region, --prune, --min-free-gb, --plan-only, ...) is passed to blocks.py. Ctrl-C stops the build.
set -u
REPO="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO" || exit 2

NAME="" WORK="$HOME/histopo-work" ARGS=("$@")
while [ $# -gt 0 ]; do
    case "$1" in
        --name) NAME="$2"; shift ;;
        --work) WORK="${2/#\~/$HOME}"; shift ;;
        -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    esac
    shift
done
[ -n "$NAME" ] || { echo "usage: scripts/build.sh --state <State> --name <prefix> --template <config.toml> [blocks.py options]"; exit 2; }
[ -d "$WORK" ] || { echo "work dir $WORK not found (external drive not mounted?)"; exit 2; }

[ -f "$HOME/.cargo/env" ] && source "$HOME/.cargo/env"
echo "building release binary..."
cargo build --release -q || { echo "cargo build failed"; exit 2; }

LOG_DIR="$WORK/blocks/${NAME}/logs"
mkdir -p "$LOG_DIR"
LOG="$LOG_DIR/blocks.log"
OUT="$LOG_DIR/build.out"
[ -f "$LOG" ] && mv "$LOG" "$LOG_DIR/blocks.$(date +%Y%m%d_%H%M%S).log"
python3 scripts/blocks.py --bin target/release/histopo "${ARGS[@]}" > "$OUT" 2>&1 &
PID=$!
trap 'echo; echo "stopping build..."; pkill -P $PID; kill $PID 2>/dev/null; exit 130' INT TERM

until [ -f "$LOG" ] || ! kill -0 $PID 2>/dev/null; do sleep 1; done
if [ -f "$LOG" ]; then
    python3 scripts/progress.py --name "$NAME" --work "$WORK" --pid $PID --open
fi
wait $PID
CODE=$?
echo "blocks.py exited $CODE (output: $OUT, log: $LOG)"
[ $CODE -ne 0 ] && tail -5 "$OUT"
exit $CODE
