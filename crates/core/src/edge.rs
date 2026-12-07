//! Scrub the residual printed neatline at the cutline edge of a clipped sheet.
//!
//! The warp cuts along the true neatline, but half of the printed (black) neatline line survives in
//! the first 1-2 opaque rows/cols. Interior shared edges are repaired by mosaic seam repair; outer
//! edges (no neighbour) would show a thin dark line. This replaces the dark fringe with the colour
//! found just inside it (one-sided extrapolation) and leaves alpha untouched so seams stay gap-free.
//!
//! A side is only touched when most of its boundary positions show the fringe, so real map content
//! that merely reaches the edge is left alone.

use rayon::prelude::*;

/// Bump when the algorithm changes; feeds the clip input hash.
pub const EDGE_VERSION: u32 = 1;

/// Pixels from the boundary inspected for the dark fringe.
const K: usize = 4;
/// Reference depths (inclusive) used for the replacement colour.
const REF_LO: usize = K + 2;
const REF_HI: usize = K + 4;
const MIN_DROP: i32 = 60;
const MAX_LUM: i32 = 160;
const MIN_FRACTION: f64 = 0.5;
const MIN_POSITIONS: usize = 16;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EdgeScrubReport {
    /// Confirmed sides: left, right, top, bottom.
    pub sides: [bool; 4],
    /// Pixels recoloured.
    pub pixels: u64,
}

fn lum(r: u8, g: u8, b: u8) -> i32 {
    (299 * r as i32 + 587 * g as i32 + 114 * b as i32) / 1000
}

/// One boundary position: (boundary index along the scan, [dark depth, ref rgb]).
struct Fix {
    start: usize,
    dstar: usize,
    rgb: [u8; 3],
}

/// Scrub all four sides of the alpha footprint in a BSQ RGBA buffer (R,G,B,A planes of w*h).
pub fn scrub_neatline_fringe(bsq: &mut [u8], w: usize, h: usize) -> EdgeScrubReport {
    let mut rep = EdgeScrubReport::default();
    if w < 2 * REF_HI + 2 || h < 2 * REF_HI + 2 || bsq.len() < 4 * w * h {
        return rep;
    }
    let n = w * h;
    // side: 0 left, 1 right (scan rows); 2 top, 3 bottom (scan columns).
    for side in 0..4usize {
        let fixes: Vec<Option<(usize, Fix)>>;
        let valid_count;
        {
            let (r_p, rest) = bsq.split_at(n);
            let (g_p, rest) = rest.split_at(n);
            let (b_p, a_p) = rest.split_at(n);
            let rows = side < 2;
            let len = if rows { h } else { w };
            let span = if rows { w } else { h };
            // Linear pixel index for scan line `t`, step position `s` along the scan direction.
            let idx = |t: usize, s: usize| -> usize {
                match side {
                    0 | 1 => t * w + s,
                    _ => s * w + t,
                }
            };
            let forward = side == 0 || side == 2;
            let res: Vec<(bool, Option<(usize, Fix)>)> = (0..len)
                .into_par_iter()
                .map(|t| {
                    // Find the first opaque position from the boundary side.
                    let mut s0 = None;
                    for k in 0..span {
                        let s = if forward { k } else { span - 1 - k };
                        if a_p[idx(t, s)] > 127 {
                            s0 = Some(k);
                            break;
                        }
                    }
                    let Some(k0) = s0 else { return (false, None) };
                    if k0 + REF_HI >= span {
                        return (false, None);
                    }
                    let px = |d: usize| -> usize {
                        let k = k0 + d;
                        idx(t, if forward { k } else { span - 1 - k })
                    };
                    if (0..=REF_HI).any(|d| a_p[px(d)] <= 127) {
                        return (false, None);
                    }
                    // Median-luminance reference among the reference depths.
                    let mut refs: Vec<(i32, usize)> = (REF_LO..=REF_HI).map(|d| (lum(r_p[px(d)], g_p[px(d)], b_p[px(d)]), px(d))).collect();
                    refs.sort_unstable();
                    let (ref_lum, ref_i) = refs[refs.len() / 2];
                    let mut dstar = None;
                    for d in 0..K {
                        let i = px(d);
                        let l = lum(r_p[i], g_p[i], b_p[i]);
                        if l < ref_lum - MIN_DROP && l < MAX_LUM {
                            dstar = Some(d);
                        }
                    }
                    let fix = dstar.map(|ds| (t, Fix { start: k0, dstar: ds, rgb: [r_p[ref_i], g_p[ref_i], b_p[ref_i]] }));
                    (true, fix)
                })
                .collect();
            valid_count = res.iter().filter(|(v, _)| *v).count();
            fixes = res.into_iter().map(|(_, f)| f).collect();
        }
        let supporting = fixes.iter().filter(|f| f.is_some()).count();
        if valid_count < MIN_POSITIONS || (supporting as f64) < MIN_FRACTION * valid_count as f64 {
            continue;
        }
        rep.sides[side] = true;
        let forward = side == 0 || side == 2;
        let span = if side < 2 { w } else { h };
        for (t, f) in fixes.into_iter().flatten() {
            for d in 0..=f.dstar {
                let k = f.start + d;
                let s = if forward { k } else { span - 1 - k };
                let i = if side < 2 { t * w + s } else { s * w + t };
                bsq[i] = f.rgb[0];
                bsq[n + i] = f.rgb[1];
                bsq[2 * n + i] = f.rgb[2];
                rep.pixels += 1;
            }
        }
    }
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 80;
    const H: usize = 60;

    fn paper() -> Vec<u8> {
        let n = W * H;
        let mut v = vec![230u8; 3 * n];
        v.extend(std::iter::repeat_n(255u8, n));
        v
    }
    fn set(b: &mut [u8], x: usize, y: usize, c: u8) {
        let n = W * H;
        for p in 0..3 {
            b[p * n + y * W + x] = c;
        }
    }
    fn get(b: &[u8], x: usize, y: usize) -> u8 {
        b[y * W + x]
    }

    #[test]
    fn scrubs_bottom_and_right() {
        let mut b = paper();
        for x in 0..W {
            set(&mut b, x, H - 1, 10);
            set(&mut b, x, H - 2, 120);
        }
        for y in 0..H {
            set(&mut b, W - 1, y, 10);
            set(&mut b, W - 2, y, 120);
        }
        let alpha_before = b[3 * W * H..].to_vec();
        let rep = scrub_neatline_fringe(&mut b, W, H);
        assert!(rep.sides[1] && rep.sides[3]);
        assert!(!rep.sides[0] && !rep.sides[2]);
        for x in 0..W {
            assert_eq!(get(&b, x, H - 1), 230);
            assert_eq!(get(&b, x, H - 2), 230);
        }
        for y in 0..H {
            assert_eq!(get(&b, W - 1, y), 230);
        }
        assert_eq!(&b[3 * W * H..], &alpha_before[..]);
    }

    #[test]
    fn slanted_edge() {
        // Footprint slanted: right boundary shifts one pixel every 20 rows.
        let n = W * H;
        let mut b = paper();
        for y in 0..H {
            let edge = W - 1 - y / 20;
            for x in edge + 1..W {
                b[3 * n + y * W + x] = 0;
            }
            set(&mut b, edge, y, 12);
            set(&mut b, edge - 1, y, 110);
        }
        let rep = scrub_neatline_fringe(&mut b, W, H);
        assert!(rep.sides[1]);
        for y in 0..H {
            let edge = W - 1 - y / 20;
            assert_eq!(get(&b, edge, y), 230);
            assert_eq!(get(&b, edge - 1, y), 230);
        }
    }

    #[test]
    fn single_road_and_interior_untouched() {
        let mut b = paper();
        // A road touching the bottom edge at one column, plus interior dark content.
        for y in H - 6..H {
            set(&mut b, 40, y, 20);
        }
        for x in 20..60 {
            set(&mut b, x, 30, 5);
        }
        let before = b.clone();
        let rep = scrub_neatline_fringe(&mut b, W, H);
        assert_eq!(rep.sides, [false; 4]);
        assert_eq!(b, before);
    }
}
