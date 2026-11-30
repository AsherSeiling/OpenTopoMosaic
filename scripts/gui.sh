#!/usr/bin/env bash
# Launch the local OpenTopoMosaic (histopo) Area & Edition Planner GUI on localhost.
# Usage: ./scripts/gui.sh [--port 8765] [--work ~/histopo-work] [--no-open]
set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PORT="8765"
WORK="${HISTOPO_WORK:-$HOME/histopo-work}"
OPEN_BROWSER=1

while [[ $# -gt 0 ]]; do
  case "$1" in
    --port)
      PORT="$2"
      shift 2
      ;;
    --work)
      WORK="$2"
      shift 2
      ;;
    --no-open)
      OPEN_BROWSER=0
      shift
      ;;
    -h|--help)
      cat <<'EOF'
Usage: ./scripts/gui.sh [--port 8765] [--work ~/histopo-work] [--no-open]

Starts a local web GUI for selecting an area of interest (BBox, state, county,
saved GeoJSON, or individual 7.5' cells), filtering/narrowing HTMC editions,
exporting histopo TOML/GeoJSON/overrides configs, and optionally running histopo.
EOF
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

WORK_EXPANDED="${WORK/#\~/$HOME}"
if [[ ! -f "$WORK_EXPANDED/catalog/htmc.sqlite" ]]; then
  echo "Warning: catalog not found at $WORK_EXPANDED/catalog/htmc.sqlite (is your work drive mounted?)" >&2
  echo "You can still open the GUI, or run './target/release/histopo catalog sync' first." >&2
fi

URL="http://127.0.0.1:${PORT}"
echo "Starting OpenTopoMosaic Planner GUI at $URL (work: $WORK_EXPANDED)"

if [[ "$OPEN_BROWSER" -eq 1 ]]; then
  (
    sleep 0.6
    if command -v open >/dev/null 2>&1; then
      open "$URL" >/dev/null 2>&1 || true
    elif command -v xdg-open >/dev/null 2>&1; then
      xdg-open "$URL" >/dev/null 2>&1 || true
    fi
  ) &
fi

exec python3 "$REPO_DIR/scripts/gui.py" --port "$PORT" --work "$WORK_EXPANDED" --repo "$REPO_DIR"
