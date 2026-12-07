# Install & Build Guide

This guide covers everything needed to install dependencies, compile **OpenTopoMosaic** (`histopo`) from source, verify PROJ/GDAL datum grids, and run your first mosaic on **macOS** or **Linux**.

---

## 1. Install System Dependencies

### macOS (Apple Silicon / Intel — Recommended)

Install [Homebrew](https://brew.sh), then install GDAL, PROJ, and optional OCR:

```bash
brew install gdal proj jpeg-turbo tesseract
```

`jpeg-turbo` (libjpeg-turbo with `libturbojpeg`) is a required build/runtime dependency: the pipeline decodes raw JPEG-in-TIFF scans and COG tiles through it so pixels are bit-identical to GDAL's decode. The core crate's `build.rs` links the Homebrew keg (`/opt/homebrew/opt/jpeg-turbo`, the same library GDAL uses), else `pkg-config libturbojpeg`; set `HISTOPO_TURBOJPEG_DIR=<prefix>` to override.

Download the **NOAA NADCON5** datum-shift grids required for NAD27 → NAD83 accuracy:

```bash
projsync --all
```

> [!IMPORTANT]
> `histopo` refuses to run if `NAD27 → NAD83` would silently fall back to a ballpark shift without `us_noaa_nadcon5_nad27_nad83_1986_conus.tif`. On macOS, always prefer Homebrew's release GDAL (`/opt/homebrew/bin`) over a MacPorts debug build (which is 5–13× slower for LUT/COG operations).

### Ubuntu / Debian Linux

```bash
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libturbojpeg0-dev gdal-bin proj-bin proj-data python3 tesseract-ocr curl
```

Fetch the NADCON5 grids (if not already packaged in `/usr/share/proj`):

```bash
sudo projsync --system-directory --all
```

### Rust Toolchain (macOS & Linux)

Install stable Rust via `rustup`:

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
```

### Optional Tools
- **QGIS** (to inspect generated `.qgs` projects and `footprints.gpkg`)
- **`numpy` + optional `opencv-python`** (`pip install numpy opencv-python`) — only needed for `scripts/align_check.py` (when `cv2` is installed, correlation runs ~18× faster via OpenCV; `--jobs N` runs sheets concurrently). The core CLI, `scripts/gui.sh`, `scripts/blocks.py`, `scripts/years.py`, and `scripts/bench_compare.py` need only Python 3's standard library.

---

## 2. Clone & Build from Source

```bash
git clone https://github.com/AsherSeiling/OpenTopoMosaic.git
cd OpenTopoMosaic
source "$HOME/.cargo/env"
cargo build --release
```

This produces `./target/release/histopo`.

### Run Tests & Lints (Optional)

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 scripts/test_gui.py -v
```

*(Note: unit and integration tests use tiny local GeoTIFF fixtures under `tests/fixtures/` and do not hit the network.)*

---

## 3. Configure Storage (`~/histopo-work`)

All downloaded scans, clipped intermediates, COGs, and reports live in `work_dir` (default `~/histopo-work`), **never** inside the Git repository.

| Area Size | Raw Downloads | Peak Clipped Intermediates | Final COGs |
|---|---:|---:|---:|
| Single county (e.g. Putnam, TN — 16–30 quads) | ~250 MB | ~1.5 GB | ~400 MB |
| Whole state (e.g. TN 703 quads / AZ 1,958 quads) | ~8–16 GB | ~1.5 GB/block (`--prune`) | ~12–30 GB |
| Entire contiguous US (`137,741` 7.5′ editions) | ~1.06 TB (pruned per block) | ~1.5 GB/block (`--prune`) | ~1.87 TB (all years) |

If building states or CONUS, symlink `~/histopo-work` to an external SSD/HDD with ample space:

```bash
ln -s "/Volumes/YourDrive/histopo-work" ~/histopo-work
```

---

## 4. Verify Environment & Sync the Catalog

Run the built-in environment doctor to verify Rust, GDAL, NADCON5 grids, Python, and free disk space:

```bash
./scripts/doctor.sh
```

Once `[OK]` across the board, sync the USGS HTMC catalog (~186,000+ scans) into SQLite:

```bash
./target/release/histopo catalog sync --config configs/putnam.toml
```

---

## 5. Launch the Planner GUI or Run via CLI

- **Visual GUI (counties, states, custom BBoxes, or entire CONUS):**
  ```bash
  ./scripts/gui.sh
  ```
  Opens `http://127.0.0.1:8765` in your browser. See the [How-To-Use Guide](how-to-use.md) for walkthroughs and screenshots.

- **Single-county CLI quick start:**
  ```bash
  ./target/release/histopo run --config configs/putnam.toml
  ```

- **State or CONUS block build:**
  ```bash
  python3 scripts/blocks.py --state Tennessee --name tn --template configs/putnam.toml --prune
  ```

- **Docker (Ubuntu 24.04 + GDAL + PROJ NADCON5 + Planner GUI):**
  ```bash
  docker build -t opentopomosaic .
  docker run -p 8765:8765 -v ~/histopo-work:/work opentopomosaic
  ```
  Then open `http://127.0.0.1:8765` in your browser.

---

## 6. Troubleshooting

- **`PREFLIGHT FAILED: NAD27->NAD83 grid transform unavailable`**
  Run `projsync --all`, or ensure `PROJ_DATA` points to the directory containing `us_noaa_nadcon5_nad27_nad83_1986_conus.tif` (on macOS Homebrew: `/opt/homebrew/share/proj`).
- **Slow `clip` or `mosaic` on macOS**
  Run `./scripts/doctor.sh` and check which GDAL binary is active. If a MacPorts debug build is picked up, install Homebrew GDAL (`brew install gdal`) or set `export HISTOPO_GDAL_BIN=/opt/homebrew/bin`.
- **`work dir ~/histopo-work not found (external drive not mounted?)`**
  Mount your external volume before launching `blocks.py` or `histopo`.
- **Missing `sys` import / permission error on `scripts/*.sh`**
  Make sure scripts are executable (`chmod +x scripts/*.sh scripts/*.py`).
