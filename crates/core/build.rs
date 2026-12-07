//! Link libjpeg-turbo's `libturbojpeg`. GDAL (libtiff) decodes the raw JPEG-in-TIFF scans with
//! libjpeg-turbo, and bit-exact parity needs the same library, so prefer the Homebrew keg that
//! GDAL links, then `pkg-config`. Override with `HISTOPO_TURBOJPEG_DIR=<prefix with lib/>`.
use std::path::Path;
use std::process::Command;

fn has_lib(dir: &Path) -> bool {
    ["libturbojpeg.dylib", "libturbojpeg.so", "libturbojpeg.a"].iter().any(|n| dir.join(n).exists())
}

fn main() {
    println!("cargo:rerun-if-env-changed=HISTOPO_TURBOJPEG_DIR");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    let mut prefixes: Vec<String> = Vec::new();
    if let Ok(d) = std::env::var("HISTOPO_TURBOJPEG_DIR") {
        prefixes.push(d);
    }
    prefixes.push("/opt/homebrew/opt/jpeg-turbo".into());
    prefixes.push("/usr/local/opt/jpeg-turbo".into());
    for p in &prefixes {
        let lib = Path::new(p).join("lib");
        if has_lib(&lib) {
            println!("cargo:rustc-link-search=native={}", lib.display());
            println!("cargo:rustc-link-lib=turbojpeg");
            return;
        }
    }
    if let Ok(out) = Command::new("pkg-config").args(["--libs", "libturbojpeg"]).output() {
        if out.status.success() {
            for tok in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                if let Some(d) = tok.strip_prefix("-L") {
                    println!("cargo:rustc-link-search=native={d}");
                } else if let Some(l) = tok.strip_prefix("-l") {
                    println!("cargo:rustc-link-lib={l}");
                }
            }
            return;
        }
    }
    panic!("libjpeg-turbo (libturbojpeg) not found: `brew install jpeg-turbo` or set HISTOPO_TURBOJPEG_DIR");
}
