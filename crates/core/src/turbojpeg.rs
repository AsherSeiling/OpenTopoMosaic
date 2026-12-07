//! Minimal FFI to libjpeg-turbo's TurboJPEG (legacy 2.x API, still shipped by 3.x). GDAL decodes
//! JPEG-in-TIFF via libtiff + libjpeg-turbo (ISLOW DCT, fancy upsampling, `JCS_RGB` output);
//! `tjDecompress2` with default flags runs the identical libjpeg path, so decoded pixels match
//! GDAL bit for bit (verified on real scans, see `raster::tests`/`tests/jpeg_parity.rs`).

use anyhow::{bail, Result};
use std::os::raw::{c_char, c_int, c_uchar, c_ulong, c_void};

const TJPF_RGB: c_int = 0;
const TJPF_GRAY: c_int = 6;

extern "C" {
    fn tjInitDecompress() -> *mut c_void;
    fn tjDestroy(handle: *mut c_void) -> c_int;
    fn tjDecompressHeader3(h: *mut c_void, buf: *const c_uchar, size: c_ulong, w: *mut c_int, hgt: *mut c_int, subsamp: *mut c_int, cs: *mut c_int) -> c_int;
    fn tjDecompress2(h: *mut c_void, buf: *const c_uchar, size: c_ulong, dst: *mut c_uchar, w: c_int, pitch: c_int, hgt: c_int, pf: c_int, flags: c_int) -> c_int;
    fn tjGetErrorStr2(h: *mut c_void) -> *const c_char;
}

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { tjDestroy(self.0) };
    }
}

thread_local! {
    static HANDLE: Handle = Handle(unsafe { tjInitDecompress() });
}

/// A decoded JPEG: `channels` is 3 (interleaved RGB) or 1 (gray).
pub struct Decoded {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub data: Vec<u8>,
}

/// Decode a complete JPEG stream (SOI..EOI) to interleaved RGB (3-component) or gray (1-component).
pub fn decode(jpeg: &[u8]) -> Result<Decoded> {
    HANDLE.with(|h| {
        let h = h.0;
        if h.is_null() {
            bail!("tjInitDecompress failed");
        }
        let err = || unsafe { std::ffi::CStr::from_ptr(tjGetErrorStr2(h)).to_string_lossy().into_owned() };
        let (mut w, mut ht, mut ss, mut cs) = (0 as c_int, 0 as c_int, 0 as c_int, 0 as c_int);
        if unsafe { tjDecompressHeader3(h, jpeg.as_ptr(), jpeg.len() as c_ulong, &mut w, &mut ht, &mut ss, &mut cs) } != 0 {
            bail!("JPEG header: {}", err());
        }
        // TJCS_GRAY == 3
        let (channels, pf) = if cs == 3 { (1usize, TJPF_GRAY) } else { (3usize, TJPF_RGB) };
        let (wu, hu) = (w as usize, ht as usize);
        let mut data = vec![0u8; wu * hu * channels];
        // flags = 0: ISLOW DCT + fancy upsampling, the libjpeg defaults libtiff keeps.
        if unsafe { tjDecompress2(h, jpeg.as_ptr(), jpeg.len() as c_ulong, data.as_mut_ptr(), w, 0, ht, pf, 0) } != 0 {
            bail!("JPEG decode: {}", err());
        }
        Ok(Decoded { width: wu, height: hu, channels, data })
    })
}

/// Splice a TIFF `JPEGTables` stream (SOI, DQT/DHT..., EOI) in front of an abbreviated TIFF
/// tile/strip stream (SOI, SOF, SOS..., EOI) so it becomes a complete JPEG.
pub fn splice_tables(tables: &[u8], abbreviated: &[u8]) -> Vec<u8> {
    let t = if tables.len() >= 4 && tables[..2] == [0xFF, 0xD8] && tables[tables.len() - 2..] == [0xFF, 0xD9] { &tables[2..tables.len() - 2] } else { &[][..] };
    let a = if abbreviated.len() >= 2 && abbreviated[..2] == [0xFF, 0xD8] { &abbreviated[2..] } else { abbreviated };
    let mut v = Vec::with_capacity(2 + t.len() + a.len());
    v.extend_from_slice(&[0xFF, 0xD8]);
    v.extend_from_slice(t);
    v.extend_from_slice(a);
    v
}
