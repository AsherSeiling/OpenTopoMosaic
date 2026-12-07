#!/usr/bin/env bash
# Preflight environment checker for OpenTopoMosaic (histopo).
# Verifies Rust release binary, GDAL release vs debug build, PROJ NADCON5 grid,
# Python 3, optional OCR/QGIS tools, and the histopo-work directory.
set -uo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="${HISTOPO_WORK:-$HOME/histopo-work}"
WORK="${WORK/#\~/$HOME}"
FAIL=0

ok()   { printf "  [OK]   %s\n" "$1"; }
warn() { printf "  [WARN] %s\n" "$1"; }
fail() { printf "  [FAIL] %s\n" "$1"; FAIL=1; }

echo "OpenTopoMosaic Environment Check"
echo "  repo: $REPO_DIR"
echo "  work: $WORK"
echo

# 1. Rust & binary
if command -v cargo >/dev/null 2>&1; then
  ok "cargo $(cargo --version | awk '{print $2}')"
elif [[ -x "$HOME/.cargo/bin/cargo" ]]; then
  ok "cargo found at ~/.cargo/bin/cargo (run 'source ~/.cargo/env')"
else
  fail "cargo not found — install Rust from https://rustup.rs"
fi

if [[ -x "$REPO_DIR/target/release/histopo" ]]; then
  ok "release binary built ($REPO_DIR/target/release/histopo)"
else
  warn "release binary not built yet — run: cargo build --release"
fi

# 2. GDAL (prefer Homebrew release build)
GDAL_BIN=""
if [[ -n "${HISTOPO_GDAL_BIN:-}" && -x "$HISTOPO_GDAL_BIN/gdalinfo" ]]; then
  GDAL_BIN="$HISTOPO_GDAL_BIN"
elif [[ -x "/opt/homebrew/bin/gdalinfo" ]]; then
  GDAL_BIN="/opt/homebrew/bin"
elif command -v gdalinfo >/dev/null 2>&1; then
  GDAL_BIN="$(dirname "$(command -v gdalinfo)")"
fi

if [[ -z "$GDAL_BIN" ]]; then
  fail "GDAL CLI tools not found — on macOS: brew install gdal; on Ubuntu: sudo apt install gdal-bin"
else
  VER="$("$GDAL_BIN/gdalinfo" --version)"
  if echo "$VER" | grep -qi "debug build"; then
    warn "GDAL at $GDAL_BIN is a debug build ($VER) — Homebrew release GDAL (/opt/homebrew/bin) is 5-13x faster"
  else
    ok "GDAL at $GDAL_BIN ($VER)"
  fi
  for tool in gdal_translate gdalwarp gdalbuildvrt gdaladdo ogr2ogr gdaltransform; do
    if [[ ! -x "$GDAL_BIN/$tool" ]] && ! command -v "$tool" >/dev/null 2>&1; then
      fail "missing GDAL tool: $tool"
    fi
  done
fi

# 3. PROJ NADCON5 grid check
if [[ -n "$GDAL_BIN" && -x "$GDAL_BIN/gdaltransform" ]]; then
  PROJ_ARG=()
  if [[ -z "${PROJ_DATA:-}" && -d "/opt/homebrew/share/proj" ]]; then
    export PROJ_DATA="/opt/homebrew/share/proj"
  fi
  export PROJ_ONLY_BEST_DEFAULT=YES
  export PROJ_NETWORK=OFF
  OUT="$(printf -- "-85.5 36.1\n" | "$GDAL_BIN/gdaltransform" -s_srs EPSG:4267 -t_srs EPSG:4269 -output_xy 2>/dev/null || true)"
  if [[ "$OUT" == *"-85.49998"* || "$OUT" == *"-85.4999"* ]]; then
    ok "NAD27 -> NAD83 via NADCON5 verified ($OUT)"
  else
    fail "NADCON5 grid check failed (output: '$OUT') — run: projsync --all"
  fi
fi

# 3b. libjpeg-turbo (TurboJPEG): required, decodes raw JPEG-in-TIFF scans and COG tiles bit-exactly like GDAL
TJ_FOUND=""
for d in "${HISTOPO_TURBOJPEG_DIR:-}" /opt/homebrew/opt/jpeg-turbo /usr/local/opt/jpeg-turbo; do
  [[ -n "$d" ]] && ls "$d"/lib/libturbojpeg.* >/dev/null 2>&1 && TJ_FOUND="$d" && break
done
if [[ -n "$TJ_FOUND" ]]; then
  ok "libjpeg-turbo (libturbojpeg) at $TJ_FOUND"
elif command -v pkg-config >/dev/null 2>&1 && pkg-config --exists libturbojpeg 2>/dev/null; then
  ok "libjpeg-turbo (libturbojpeg) $(pkg-config --modversion libturbojpeg) via pkg-config"
else
  fail "libjpeg-turbo (libturbojpeg) not found — macOS: brew install jpeg-turbo; Ubuntu: sudo apt install libturbojpeg0-dev"
fi

# 4. Python & optional tools
if command -v python3 >/dev/null 2>&1; then
  ok "python3 $(python3 --version | awk '{print $2}') (GUI, blocks.py, years.py, bench_compare.py ready)"
else
  fail "python3 not found"
fi
if command -v tesseract >/dev/null 2>&1; then
  ok "tesseract OCR installed (title_check)"
else
  warn "tesseract not installed (macOS Vision fallback will compile on first plan, or brew install tesseract)"
fi

# 5. Work dir & catalog
if [[ -d "$WORK" ]]; then
  FREE_GB="$(df -k "$WORK" | awk 'NR==2 {printf "%.1f", $4/1048576}')"
  ok "work dir exists ($FREE_GB GB free)"
  if [[ -f "$WORK/catalog/htmc.sqlite" ]]; then
    ROWS="$(python3 -c "import sqlite3; print(sqlite3.connect('file:$WORK/catalog/htmc.sqlite?mode=ro', uri=True).execute('SELECT count(*) FROM sheets').fetchone()[0])" 2>/dev/null || echo "?")"
    ok "catalog synced ($ROWS HTMC rows in htmc.sqlite)"
  else
    warn "catalog not synced yet — run: ./target/release/histopo catalog sync --config configs/putnam.toml"
  fi
else
  warn "work dir $WORK does not exist yet (mount external drive or run histopo catalog sync)"
fi

echo
if [[ "$FAIL" -eq 0 ]]; then
  echo "Environment check passed."
else
  echo "Environment check found failures (see [FAIL] items above)."
fi
exit "$FAIL"
