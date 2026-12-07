//! Content checks: is the scan really the quad the catalog says it is?
//!
//! The HTMC occasionally files a scan under the wrong quad (Tennessee: `TN_Clifton_148996_1968`
//! is the Clinton quadrangle, georeferenced onto Clifton). Two checks, sharing one store in
//! `<work>/catalog/` so results carry across AOIs and blocks:
//!
//! * **Title block** (plan stage): the printed quad name is read by OCR from the top-right title
//!   and the bottom-right corner label of the raw scan (tesseract when installed, else the macOS
//!   Vision framework through a small Swift helper compiled on first use). The verdict is
//!   `Mismatch` only when a *different* "<NAME> QUADRANGLE" is read and that name appears at
//!   least twice (title and corner label agree); unreadable titles are `Uncertain` and never
//!   exclude a scan. Mismatched scans are excluded and selection falls back to the next edition.
//! * **Duplicate content** (after QA): a 48x60 high-passed grey fingerprint of every clipped
//!   sheet is compared with every fingerprint in the store. Different quads correlate below
//!   about 0.15, a scan of another quad's map above 0.8; `DUP_THRESHOLD` is 0.5. Of a duplicate
//!   pair, the scan whose title does not confirm its own name is excluded; if neither can be
//!   told apart the pair is reported for review.

use crate::{Gdal, Layout};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Bump when the title-reading recipe changes (cached verdicts of older versions are redone).
pub const TITLE_VERSION: u32 = 2;
pub const DUP_THRESHOLD: f64 = 0.5;
/// Bump when fingerprints change. 1: only (nearly) fully opaque sheets are fingerprinted, so a gap
/// filler cut to a small fill region (mostly transparent, dominated by its cut edge) no longer
/// "matches" unrelated sheets.
pub const FP_VERSION: u32 = 1;
/// Least opaque share of the fingerprint raster (a whole clipped sheet is ~1.0).
pub const MIN_FP_OPAQUE: f64 = 0.9;
const FP_W: usize = 48;
const FP_H: usize = 60;
const FP_K: usize = 7;
const FP_MARGIN: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Match,
    Mismatch,
    Uncertain,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TitleCheck {
    pub verdict: Verdict,
    /// The quad name read from the title ("" when nothing usable was read).
    pub read: String,
    pub backend: String,
    pub version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fingerprint {
    /// `FP_VERSION` it was made with (0 = before versioning); older entries are recomputed / ignored.
    #[serde(default)]
    pub version: u32,
    pub cell: String,
    pub name: String,
    /// i8 vector, hex encoded.
    pub v: String,
}

/// Shared per-scan results, `<work>/catalog/content_check.json` (titles, exclusions) and
/// `<work>/catalog/fingerprints.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ContentStore {
    #[serde(default)]
    pub titles: BTreeMap<u64, TitleCheck>,
    /// scan_id -> reason. Excluded scans are never selected (like a blacklist, for every AOI).
    #[serde(default)]
    pub excluded: BTreeMap<u64, String>,
    #[serde(skip)]
    pub fingerprints: BTreeMap<u64, Fingerprint>,
}

impl ContentStore {
    fn paths(layout: &Layout) -> (PathBuf, PathBuf) {
        (layout.catalog_dir().join("content_check.json"), layout.catalog_dir().join("fingerprints.json"))
    }
    /// Load only `content_check.json` (titles + exclusions), skipping `fingerprints.json`.
    pub fn load_titles(layout: &Layout) -> ContentStore {
        let (a, _) = Self::paths(layout);
        let mut s: ContentStore = std::fs::read(&a).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        // When TITLE_VERSION bumps, drop stale auto-exclusions from older OCR mismatch checks so they are re-evaluated.
        s.excluded.retain(|id, why| {
            !why.starts_with("title reads ") || s.titles.get(id).is_some_and(|t| t.version == TITLE_VERSION)
        });
        s
    }
    pub fn load(layout: &Layout) -> ContentStore {
        let (_, b) = Self::paths(layout);
        let mut s = Self::load_titles(layout);
        s.fingerprints = std::fs::read(&b).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        s
    }
    /// Persist only `content_check.json` (atomic PID/seq temp rename).
    pub fn save_titles(&self, layout: &Layout) -> Result<()> {
        let (a, _) = Self::paths(layout);
        crate::report::write_json(&a, self)
    }
    pub fn save(&self, layout: &Layout) -> Result<()> {
        static FP_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let (_, b) = Self::paths(layout);
        self.save_titles(layout)?;
        let seq = FP_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = PathBuf::from(format!("{}.tmp.{}.{}", b.display(), std::process::id(), seq));
        std::fs::write(&tmp, serde_json::to_vec(&self.fingerprints)?)?;
        std::fs::rename(&tmp, &b)?;
        Ok(())
    }
    /// A title result that is current (right recipe version).
    pub fn title(&self, id: u64) -> Option<&TitleCheck> {
        self.titles.get(&id).filter(|t| t.version == TITLE_VERSION)
    }
}

// ---------------------------------------------------------------------------------------------
// Title block

fn compact(s: &str) -> String {
    s.to_uppercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// Spellings of a catalog name as it may be printed (MOUNT/MT, SAINT/ST, FORT/FT, MOUNTAIN/MTN).
fn variants(name: &str) -> Vec<String> {
    let words: Vec<String> = name.to_uppercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect();
    let alt = |w: &str| -> Option<&'static str> {
        Some(match w {
            "MOUNT" => "MT",
            "MT" => "MOUNT",
            "SAINT" => "ST",
            "ST" => "SAINT",
            "FORT" => "FT",
            "FT" => "FORT",
            "MOUNTAIN" => "MTN",
            "MTN" => "MOUNTAIN",
            _ => return None,
        })
    };
    let mut out = vec![words.concat()];
    let swapped: Vec<String> = words.iter().map(|w| alt(w).map(String::from).unwrap_or_else(|| w.clone())).collect();
    out.push(swapped.concat());
    out.dedup();
    out
}

/// Judge OCR text of a scan's title/corner against the catalog `name`.
/// Consonant skeleton of a compacted name (vowels and Y dropped): catalog spellings that differ
/// only in vowels ("Colemen Gap" / "COLEMAN GAP" / "COLMAN GAP") share it, while different quads
/// one consonant apart (Clifton / Clinton) do not.
fn skeleton(s: &str) -> String {
    s.chars().filter(|c| !"AEIOUY".contains(*c)).collect()
}

fn ocr_norm(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '0' => 'O',
            '1' => 'I',
            '5' => 'S',
            '8' => 'S',
            other => other,
        })
        .collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut dp: Vec<usize> = (0..=b.len()).collect();
    for (i, &ca) in a.iter().enumerate() {
        let mut prev = dp[0];
        dp[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cur = dp[j + 1];
            let sub = prev + usize::from(ca != cb);
            dp[j + 1] = sub.min(dp[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    dp[b.len()]
}

pub fn judge(name: &str, text: &str) -> (Verdict, String) {
    let t = compact(text);
    if variants(name).iter().any(|v| v.len() >= 2 && t.contains(v.as_str())) {
        return (Verdict::Match, name.to_uppercase());
    }
    for line in text.lines() {
        let u = line.to_uppercase();
        let Some(i) = u.find("QUADRANGLE") else { continue };
        let cand = u[..i].trim().trim_matches(|c: char| !c.is_ascii_alphanumeric()).to_string();
        let c = compact(&cand);
        if c.len() >= 3 && t.matches(c.as_str()).count() >= 2 {
            let c_ocr = ocr_norm(&c);
            let matched = variants(name).iter().any(|v| {
                (skeleton(v).len() >= 4 && (skeleton(v) == skeleton(&c) || skeleton(&ocr_norm(v)) == skeleton(&c_ocr)))
                    || (v.len().min(c_ocr.len()) >= 8 && edit_distance(v, &c_ocr) <= 1)
            });
            if matched {
                return (Verdict::Match, cand);
            }
            return (Verdict::Mismatch, cand);
        }
    }
    (Verdict::Uncertain, String::new())
}

#[derive(Debug, Clone)]
pub enum Ocr {
    Tesseract(PathBuf),
    Vision(PathBuf),
}

impl Ocr {
    pub fn name(&self) -> &'static str {
        match self {
            Ocr::Tesseract(_) => "tesseract",
            Ocr::Vision(_) => "vision",
        }
    }
    fn read(&self, img: &Path) -> Result<String> {
        let out = match self {
            Ocr::Tesseract(p) => std::process::Command::new(p).arg(img).arg("stdout").args(["--psm", "11"]).output()?,
            Ocr::Vision(p) => std::process::Command::new(p).arg(img).output()?,
        };
        if !out.status.success() {
            bail!("{} failed on {}", self.name(), img.display());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

const VISION_SRC: &str = r#"import Foundation
import Vision
import ImageIO
let url = URL(fileURLWithPath: CommandLine.arguments[1])
guard let src = CGImageSourceCreateWithURL(url as CFURL, nil), let img = CGImageSourceCreateImageAtIndex(src, 0, nil) else { exit(1) }
let req = VNRecognizeTextRequest()
req.recognitionLevel = .accurate
req.usesLanguageCorrection = false
do { try VNImageRequestHandler(cgImage: img, options: [:]).perform([req]) } catch { exit(2) }
for o in req.results ?? [] { if let t = o.topCandidates(1).first { print(t.string) } }
"#;

fn on_path(tool: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into(), "/opt/local/bin".into()]).map(|d| d.join(tool)).find(|p| p.is_file())
}

/// Pick an OCR backend: tesseract if installed, else (macOS) the Vision helper, compiled into
/// `<work>/catalog/bin/` on first use. None = title check unavailable (scans are kept).
pub fn ocr_backend(layout: &Layout) -> Option<Ocr> {
    if let Some(p) = on_path("tesseract") {
        return Some(Ocr::Tesseract(p));
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let bin = layout.catalog_dir().join("bin").join(format!("vision_ocr_v{TITLE_VERSION}"));
    if bin.is_file() {
        return Some(Ocr::Vision(bin));
    }
    let swiftc = on_path("swiftc").or_else(|| Some(PathBuf::from("/usr/bin/swiftc")).filter(|p| p.is_file()))?;
    let dir = bin.parent()?.to_path_buf();
    std::fs::create_dir_all(&dir).ok()?;
    let src = dir.join("vision_ocr.swift");
    std::fs::write(&src, VISION_SRC).ok()?;
    let ok = std::process::Command::new(swiftc).args(["-O", "-o"]).arg(&bin).arg(&src).output().map(|o| o.status.success()).unwrap_or(false);
    if ok {
        Some(Ocr::Vision(bin))
    } else {
        tracing::warn!("could not compile the Vision OCR helper; title check unavailable");
        None
    }
}

/// Read the title block (top right) and corner label (bottom right) of a raw scan and judge
/// them against `name`. `src` is a local path or a URL (read with /vsicurl/, windowed).
pub fn title_check(gdal: &Gdal, ocr: &Ocr, src: &str, name: &str, tmp: &Path) -> Result<TitleCheck> {
    let path = if src.starts_with("http://") || src.starts_with("https://") { format!("/vsicurl/{src}") } else { src.to_string() };
    let cfgs = ["--config", "GDAL_DISABLE_READDIR_ON_OPEN", "EMPTY_DIR", "--config", "GDAL_HTTP_USERAGENT", "histopo/0.1", "--config", "CPL_VSIL_CURL_ALLOWED_EXTENSIONS", ".tif"];
    let mut a: Vec<&str> = cfgs[..6].to_vec();
    a.extend(["-json", &path]);
    let info: serde_json::Value = serde_json::from_str(&gdal.run("gdalinfo", &a)?)?;
    let (w, h) = (info["size"][0].as_u64().unwrap_or(0) as f64, info["size"][1].as_u64().unwrap_or(0) as f64);
    anyhow::ensure!(w > 0.0 && h > 0.0, "no size for {src}");
    let palette = info["bands"][0]["colorInterpretation"].as_str() == Some("Palette");
    std::fs::create_dir_all(tmp)?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut text = String::new();
    // (x0, y0, x1, y1) as fractions of the scan
    for (k, (x0, y0, x1, y1)) in [(0.45, 0.0, 1.0, 0.055), (0.55, 0.915, 1.0, 1.0)].into_iter().enumerate() {
        let out = tmp.join(format!("title_{}_{seq}_{k}.png", std::process::id()));
        let win = [(x0 * w).round(), (y0 * h).round(), ((x1 - x0) * w).round(), ((y1 - y0) * h).round()].map(|v| v.to_string());
        let mut args: Vec<&str> = cfgs.to_vec();
        args.extend(["-q", "-of", "PNG", "-srcwin", &win[0], &win[1], &win[2], &win[3]]);
        if palette {
            args.extend(["-expand", "rgb"]);
        } else {
            args.extend(["-b", "1", "-b", "2", "-b", "3"]);
        }
        let outs = out.display().to_string();
        args.extend([path.as_str(), outs.as_str()]);
        let r = gdal.run("gdal_translate", &args).and_then(|_| ocr.read(&out));
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(out.with_extension("png.aux.xml"));
        text.push_str(&r.with_context(|| format!("title block of {src}"))?);
        text.push('\n');
    }
    let (verdict, read) = judge(name, &text);
    Ok(TitleCheck { verdict, read, backend: ocr.name().into(), version: TITLE_VERSION })
}

// ---------------------------------------------------------------------------------------------
// Fingerprint

/// High-passed grey fingerprint of a clipped (neatline-cropped) sheet.
/// `window` = the sheet's lon/lat bounds when `src` is a mosaic (sheet clips already pruned).
pub fn fingerprint(gdal: &Gdal, src: &Path, window: Option<&crate::Bounds>, tmp: &Path) -> Result<Vec<i8>> {
    std::fs::create_dir_all(tmp)?;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let out = tmp.join(format!("fp_{}_{}.bin", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let (ws, hs) = (FP_W.to_string(), FP_H.to_string());
    let mut args: Vec<String> = ["-q", "-of", "ENVI", "-co", "INTERLEAVE=BSQ", "-ot", "Byte", "-r", "average", "-outsize", &ws, &hs, "-b", "1", "-b", "2", "-b", "3", "-b", "mask"].iter().map(|s| s.to_string()).collect();
    if let Some(b) = window {
        args.extend(["-projwin_srs".into(), "EPSG:4326".into(), "-projwin".into(), b.west.to_string(), b.north.to_string(), b.east.to_string(), b.south.to_string()]);
    }
    args.extend([src.display().to_string(), out.display().to_string()]);
    gdal.run("gdal_translate", &args)?;
    let raw = std::fs::read(&out);
    for ext in ["hdr", "bin.aux.xml"] {
        let _ = std::fs::remove_file(out.with_extension(ext));
    }
    let _ = std::fs::remove_file(&out);
    let raw = raw?;
    let n = FP_W * FP_H;
    anyhow::ensure!(raw.len() >= 4 * n, "short fingerprint read");
    let opaque = raw[3 * n..4 * n].iter().map(|&a| a as f64 / 255.0).sum::<f64>() / n as f64;
    anyhow::ensure!(opaque >= MIN_FP_OPAQUE, "only {:.0}% of the raster is map (fill region?): not fingerprinted", opaque * 100.0);
    let grey: Vec<f64> = (0..n).map(|i| (raw[i] as f64 + raw[n + i] as f64 + raw[2 * n + i] as f64) / 3.0).collect();
    Ok(fingerprint_of(&grey))
}

/// Fingerprint of a FP_W x FP_H grey image: minus its KxK box blur, margin dropped,
/// zero mean, scaled to i8.
pub fn fingerprint_of(grey: &[f64]) -> Vec<i8> {
    let r = (FP_K / 2) as isize;
    let at = |x: isize, y: isize| grey[(y.clamp(0, FP_H as isize - 1) as usize) * FP_W + x.clamp(0, FP_W as isize - 1) as usize];
    let mut v = Vec::with_capacity((FP_W - 2 * FP_MARGIN) * (FP_H - 2 * FP_MARGIN));
    for y in FP_MARGIN..FP_H - FP_MARGIN {
        for x in FP_MARGIN..FP_W - FP_MARGIN {
            let mut s = 0.0;
            for dy in -r..=r {
                for dx in -r..=r {
                    s += at(x as isize + dx, y as isize + dy);
                }
            }
            v.push(grey[y * FP_W + x] - s / (FP_K * FP_K) as f64);
        }
    }
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    let max = v.iter().map(|x| (x - mean).abs()).fold(1e-9, f64::max);
    v.iter().map(|x| ((x - mean) / max * 127.0).round() as i8).collect()
}

/// Pearson correlation of two fingerprints (0 for mismatched lengths or flat input).
pub fn similarity(a: &[i8], b: &[i8]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x as f64, *y as f64);
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa == 0.0 || bb == 0.0 {
        0.0
    } else {
        ab / (aa * bb).sqrt()
    }
}

pub fn encode(v: &[i8]) -> String {
    hex::encode(v.iter().map(|x| *x as u8).collect::<Vec<u8>>())
}

pub fn decode(s: &str) -> Vec<i8> {
    hex::decode(s).map(|b| b.into_iter().map(|x| x as i8).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_verdicts() {
        // the real case: Clifton catalog entry, Clinton map
        let t = "UNITED STATES\nCLINTON QUADRANGLE\nTENNESSEE-ANDERSON CO.\n(NORRIS 137-NE)\nCLINTON, TENN.\nN3600-W8407.5/7.5\n";
        assert_eq!(judge("Clifton", t), (Verdict::Mismatch, "CLINTON".into()));
        assert_eq!(judge("Clinton", t).0, Verdict::Match);
        // catalog misspelling: vowel-only differences are the same quad
        let c = "COLEMAN GAP QUADRANGLE\nTENNESSEE\nCOLEMAN GAP, TENN.";
        assert_eq!(judge("Colemen Gap", c).0, Verdict::Match);
        assert_eq!(judge("Colemen Gap", "COLMAN GAP QUADRANGLE\nCOLMAN GAP").0, Verdict::Match);
        assert_eq!(judge("Cedar Creek", "CEDAR GROVE QUADRANGLE\nCEDAR GROVE, TENN.").0, Verdict::Mismatch);
        // spacing / abbreviations
        assert_eq!(judge("Mc Cloud", "McCLOUD QUADRANGLE\nMcCLOUD, TENN.").0, Verdict::Match);
        assert_eq!(judge("Mount Guyot", "MT. GUYOT QUADRANGLE").0, Verdict::Match);
        // minor catalog typos / plural differences / OCR digit confusions found on Maine & national builds
        assert_eq!(judge("St. John Ponds Depot", "ST. JOHN POND DEPOT QUADRANGLE\nST. JOHN POND DEPOT").0, Verdict::Match);
        assert_eq!(judge("North Whitefied", "NORTH WHITEFIELD QUADRANGLE\nNORTH WHITEFIELD, MAINE").0, Verdict::Match);
        assert_eq!(judge("Blye Canyon SE", "BLYE CANYON 8E QUADRANGLE\nBLYE CANYON 8E").0, Verdict::Match);
        // unreadable or single read: never a mismatch
        assert_eq!(judge("Clifton", "CL1FT0N QUADRANGLE").0, Verdict::Uncertain);
        assert_eq!(judge("Clifton", "OTHER QUADRANGLE").0, Verdict::Uncertain);
        assert_eq!(judge("Clifton", "").0, Verdict::Uncertain);
        // "QUADRANGLE LOCATION" diagram label is not a name
        assert_eq!(judge("Clifton", "QUADRANGLE LOCATION\nQUADRANGLE LOCATION").0, Verdict::Uncertain);
    }

    #[test]
    fn fingerprints_separate_maps() {
        let img = |seed: u64| -> Vec<f64> {
            let mut s = seed;
            (0..FP_W * FP_H)
                .map(|_| {
                    s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    ((s >> 33) % 256) as f64
                })
                .collect()
        };
        let a = img(1);
        let mut a2 = a.clone();
        for (i, p) in a2.iter_mut().enumerate() {
            *p = (*p * 0.8 + 30.0 + (i % 7) as f64).min(255.0); // same map, other scan/colour
        }
        let (fa, fa2, fb) = (fingerprint_of(&a), fingerprint_of(&a2), fingerprint_of(&img(2)));
        assert!(similarity(&fa, &fa2) > 0.9);
        assert!(similarity(&fa, &fb).abs() < 0.2);
        assert_eq!(decode(&encode(&fa)), fa);
    }

    #[test]
    fn load_titles_ignores_fingerprints_and_preserves_them_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path(), "t");
        std::fs::create_dir_all(layout.catalog_dir()).unwrap();
        let fp_path = layout.catalog_dir().join("fingerprints.json");
        std::fs::write(&fp_path, b"not-even-parsed-or-touched").unwrap();

        let mut st = ContentStore::default();
        st.titles.insert(
            42,
            TitleCheck { verdict: Verdict::Match, read: "TEST".into(), backend: "vision".into(), version: TITLE_VERSION },
        );
        st.titles.insert(
            99,
            TitleCheck { verdict: Verdict::Mismatch, read: "WRONG".into(), backend: "vision".into(), version: TITLE_VERSION },
        );
        st.excluded.insert(99, "title reads \"WRONG QUADRANGLE\", catalog says TEST".into());
        st.save_titles(&layout).unwrap();

        let reloaded = ContentStore::load_titles(&layout);
        assert!(reloaded.fingerprints.is_empty());
        assert_eq!(reloaded.titles.get(&42).map(|t| t.verdict), Some(Verdict::Match));
        assert_eq!(reloaded.excluded.len(), 1);
        assert_eq!(std::fs::read(&fp_path).unwrap(), b"not-even-parsed-or-touched");
    }
}
