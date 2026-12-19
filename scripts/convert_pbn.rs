//! Tap Color - Line-Preserving Paint-by-Number Converter (Rust CLI)
//! Extracts crisp ink linework as a transparent overlay and segments
//! natural enclosed regions directly as they appear in the illustration.
//!
//! Usage:
//!   convert_pbn_bin <raw_rgba_bin> <W> <output_id> <title> <artist> <out_json> <out_lines_rgba> <line_art_url> [worldW] [colorArtUrl]

use std::collections::HashMap;
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::process;

#[inline]
fn rgb_to_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{:02X}{:02X}{:02X}", r, g, b)
}

#[inline]
fn rgb_to_lab(r: f64, g: f64, b: f64) -> [f64; 3] {
    let mut sr = r / 255.0;
    let mut sg = g / 255.0;
    let mut sb = b / 255.0;
    sr = if sr > 0.04045 { ((sr + 0.055) / 1.055).powf(2.4) } else { sr / 12.92 };
    sg = if sg > 0.04045 { ((sg + 0.055) / 1.055).powf(2.4) } else { sg / 12.92 };
    sb = if sb > 0.04045 { ((sb + 0.055) / 1.055).powf(2.4) } else { sb / 12.92 };

    let x = (sr * 0.4124 + sg * 0.3576 + sb * 0.1805) / 0.95047;
    let y = (sr * 0.2126 + sg * 0.7152 + sb * 0.0722) / 1.00000;
    let z = (sr * 0.0193 + sg * 0.1192 + sb * 0.9505) / 1.08883;

    let f = |t: f64| -> f64 {
        if t > 0.008856 { t.cbrt() } else { (7.787 * t) + 16.0 / 116.0 }
    };
    let fx = f(x);
    let fy = f(y);
    let fz = f(z);
    [(116.0 * fy) - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

#[inline]
fn lab_dist(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    let dl = a[0] - b[0];
    let da = a[1] - b[1];
    let db = a[2] - b[2];
    (dl * dl + da * da + db * db).sqrt()
}

#[inline]
fn js_round(v: f64) -> i64 {
    // JS Math.round(x) rounds half towards +infinity: floor(x + 0.5)
    (v + 0.5).floor() as i64
}

#[derive(Clone, Copy)]
struct Pt {
    x: f64,
    y: f64,
}

fn write_json_str<W: Write>(out: &mut W, s: &str) -> std::io::Result<()> {
    out.write_all(b"\"")?;
    for ch in s.chars() {
        match ch {
            '"' => out.write_all(b"\\\"")?,
            '\\' => out.write_all(b"\\\\")?,
            '\n' => out.write_all(b"\\n")?,
            '\r' => out.write_all(b"\\r")?,
            '\t' => out.write_all(b"\\t")?,
            c if (c as u32) < 0x20 => write!(out, "\\u{:04x}", c as u32)?,
            c => {
                let mut buf = [0u8; 4];
                out.write_all(c.encode_utf8(&mut buf).as_bytes())?;
            }
        }
    }
    out.write_all(b"\"")
}

fn write_num<W: Write>(out: &mut W, v: f64) -> std::io::Result<()> {
    // Values are rounded to 0.1; format cleanly like JS (e.g. 12 instead of 12.0, 12.3 as 12.3)
    let r = (v * 10.0).round() / 10.0;
    if (r - r.round()).abs() < 1e-9 {
        write!(out, "{}", r.round() as i64)
    } else {
        write!(out, "{:.1}", r)
    }
}

fn get_sq_seg_dist(p: Pt, p1: Pt, p2: Pt) -> f64 {
    let mut x = p1.x;
    let mut y = p1.y;
    let dx = p2.x - x;
    let dy = p2.y - y;
    if dx != 0.0 || dy != 0.0 {
        let t = ((p.x - x) * dx + (p.y - y) * dy) / (dx * dx + dy * dy);
        if t > 1.0 {
            x = p2.x;
            y = p2.y;
        } else if t > 0.0 {
            x += dx * t;
            y += dy * t;
        }
    }
    (p.x - x) * (p.x - x) + (p.y - y) * (p.y - y)
}

fn simplify_dp(pts: &[Pt], sq_tol: f64) -> Vec<Pt> {
    if pts.len() <= 4 {
        return pts.to_vec();
    }
    let mut keep = vec![0u8; pts.len()];
    keep[0] = 1;
    keep[pts.len() - 1] = 1;
    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((s, e)) = stack.pop() {
        let mut max_d = 0.0;
        let mut max_idx = s;
        for i in (s + 1)..e {
            let d = get_sq_seg_dist(pts[i], pts[s], pts[e]);
            if d > max_d {
                max_d = d;
                max_idx = i;
            }
        }
        if max_d > sq_tol {
            keep[max_idx] = 1;
            if max_idx - s > 1 {
                stack.push((s, max_idx));
            }
            if e - max_idx > 1 {
                stack.push((max_idx, e));
            }
        }
    }
    let mut out = Vec::new();
    for (i, &pt) in pts.iter().enumerate() {
        if keep[i] != 0 {
            out.push(pt);
        }
    }
    out
}

fn smooth_and_simplify_loop(raw_pts: &[Pt], scale_factor: f64, inv_scale: f64) -> Vec<Pt> {
    if raw_pts.len() < 4 {
        return raw_pts.to_vec();
    }
    let n = raw_pts.len();
    let mut dedup = Vec::with_capacity(n);
    for i in 0..n {
        let prev = raw_pts[(i + n - 1) % n];
        let curr = raw_pts[i];
        let next = raw_pts[(i + 1) % n];
        let cross1 = (curr.x - prev.x) * (next.y - curr.y);
        let cross2 = (curr.y - prev.y) * (next.x - curr.x);
        if (cross1 - cross2).abs() > 1e-9 {
            dedup.push(curr);
        }
    }
    if dedup.len() < 3 {
        return raw_pts.to_vec();
    }

    let mut pts = dedup;
    for _pass in 0..2 {
        let m = pts.len();
        let mut tmp = Vec::with_capacity(m);
        for i in 0..m {
            let p0 = pts[(i + m - 1) % m];
            let p1 = pts[i];
            let p2 = pts[(i + 1) % m];
            tmp.push(Pt {
                x: p1.x + 0.35 * ((p0.x + p2.x) * 0.5 - p1.x),
                y: p1.y + 0.35 * ((p0.y + p2.y) * 0.5 - p1.y),
            });
        }
        let mut nxt = Vec::with_capacity(m);
        for i in 0..m {
            let p0 = tmp[(i + m - 1) % m];
            let p1 = tmp[i];
            let p2 = tmp[(i + 1) % m];
            nxt.push(Pt {
                x: p1.x - 0.36 * ((p0.x + p2.x) * 0.5 - p1.x),
                y: p1.y - 0.36 * ((p0.y + p2.y) * 0.5 - p1.y),
            });
        }
        pts = nxt;
    }

    let mut closed = pts.clone();
    closed.push(pts[0]);
    let dp_tol = 0.6 * scale_factor;
    let mut simp = simplify_dp(&closed, dp_tol * dp_tol);
    if simp.len() > 1 {
        simp.pop();
    }
    simp.into_iter()
        .map(|p| Pt {
            x: (js_round(p.x * inv_scale * 10.0) as f64) / 10.0,
            y: (js_round(p.y * inv_scale * 10.0) as f64) / 10.0,
        })
        .collect()
}

fn signed_area(lp: &[Pt]) -> f64 {
    let mut a = 0.0;
    let n = lp.len();
    for i in 0..n {
        let p1 = lp[i];
        let p2 = lp[(i + 1) % n];
        a += p1.x * p2.y - p2.x * p1.y;
    }
    a * 0.5
}

fn parse_bg_rect(bg_mode: &str, w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    if !bg_mode.starts_with("none") {
        return None;
    }
    if let Some(rest) = bg_mode.strip_prefix("none:") {
        let parts: Vec<&str> = rest.split(',').collect();
        if parts.len() == 4 {
            if let (Ok(x0), Ok(y0), Ok(x1), Ok(y1)) = (
                parts[0].trim().parse::<usize>(),
                parts[1].trim().parse::<usize>(),
                parts[2].trim().parse::<usize>(),
                parts[3].trim().parse::<usize>(),
            ) {
                let cx0 = x0.min(w);
                let cy0 = y0.min(h);
                let cx1 = x1.min(w).max(cx0);
                let cy1 = y1.min(h).max(cy0);
                return Some((cx0, cy0, cx1, cy1));
            }
        }
    }
    Some((0, 0, w, h))
}

fn apply_painterly_preprocess(data: &mut [u8], w: usize, h: usize, rect: Option<(usize, usize, usize, usize)>) {
    let sw = (w / 2).max(1);
    let sh = (h / 2).max(1);
    let sn = sw * sh;

    // 2x box-average downsample to sw x sh
    let mut cur_r = vec![0.0f32; sn];
    let mut cur_g = vec![0.0f32; sn];
    let mut cur_b = vec![0.0f32; sn];
    for sy in 0..sh {
        let y0 = sy * 2;
        let y1 = (y0 + 1).min(h - 1);
        for sx in 0..sw {
            let x0 = sx * 2;
            let x1 = (x0 + 1).min(w - 1);
            let idxs = [y0 * w + x0, y0 * w + x1, y1 * w + x0, y1 * w + x1];
            let mut sr = 0.0f32;
            let mut sg = 0.0f32;
            let mut sb = 0.0f32;
            for &pi in &idxs {
                let o = pi * 4;
                sr += data[o] as f32;
                sg += data[o + 1] as f32;
                sb += data[o + 2] as f32;
            }
            let si = sy * sw + sx;
            cur_r[si] = sr * 0.25;
            cur_g[si] = sg * 0.25;
            cur_b[si] = sb * 0.25;
        }
    }

    // 2-pass edge-preserving bilateral filter (radius 3, sigma_s=2.5, sigma_r=32.0)
    const RAD: isize = 3;
    const SIGMA_S2: f32 = 2.0 * 2.5 * 2.5;
    const SIGMA_R2: f32 = 2.0 * 32.0 * 32.0;
    let mut spatial = [0.0f32; 49];
    for dy in -RAD..=RAD {
        for dx in -RAD..=RAD {
            let d2 = (dx * dx + dy * dy) as f32;
            spatial[((dy + RAD) * 7 + (dx + RAD)) as usize] = (-d2 / SIGMA_S2).exp();
        }
    }
    const LUT_MAX: usize = 3 * 255 * 255;
    let lut_step: usize = 64;
    let lut_len = (LUT_MAX / lut_step) + 2;
    let mut range_lut = vec![0.0f32; lut_len];
    for i in 0..lut_len {
        let d2 = (i * lut_step) as f32;
        range_lut[i] = (-d2 / SIGMA_R2).exp();
    }

    let mut nxt_r = vec![0.0f32; sn];
    let mut nxt_g = vec![0.0f32; sn];
    let mut nxt_b = vec![0.0f32; sn];

    for _pass in 0..2 {
        for y in 0..sh {
            let iy = y as isize;
            for x in 0..sw {
                let ix = x as isize;
                let ci = y * sw + x;
                let cr = cur_r[ci];
                let cg = cur_g[ci];
                let cb = cur_b[ci];
                let mut wr = 0.0f32;
                let mut wg = 0.0f32;
                let mut wb = 0.0f32;
                let mut wsum = 0.0f32;
                for dy in -RAD..=RAD {
                    let ny = iy + dy;
                    if ny < 0 || ny >= sh as isize {
                        continue;
                    }
                    let nrow = (ny as usize) * sw;
                    let srow = ((dy + RAD) * 7) as usize;
                    for dx in -RAD..=RAD {
                        let nx = ix + dx;
                        if nx < 0 || nx >= sw as isize {
                            continue;
                        }
                        let ni = nrow + nx as usize;
                        let dr = cur_r[ni] - cr;
                        let dg = cur_g[ni] - cg;
                        let db = cur_b[ni] - cb;
                        let d2 = (dr * dr + dg * dg + db * db) as usize;
                        let li = (d2 / lut_step).min(lut_len - 1);
                        let wt = spatial[srow + (dx + RAD) as usize] * range_lut[li];
                        wr += cur_r[ni] * wt;
                        wg += cur_g[ni] * wt;
                        wb += cur_b[ni] * wt;
                        wsum += wt;
                    }
                }
                let inv = if wsum > 0.0 { 1.0 / wsum } else { 1.0 };
                nxt_r[ci] = wr * inv;
                nxt_g[ci] = wg * inv;
                nxt_b[ci] = wb * inv;
            }
        }
        std::mem::swap(&mut cur_r, &mut nxt_r);
        std::mem::swap(&mut cur_g, &mut nxt_g);
        std::mem::swap(&mut cur_b, &mut nxt_b);
    }

    // Deterministic K-means quantization (K=22, 12 iterations)
    const K: usize = 22;
    let (rx0, ry0, rx1, ry1) = match rect {
        Some((x0, y0, x1, y1)) => (x0 / 2, y0 / 2, (x1 / 2).min(sw), (y1 / 2).min(sh)),
        None => (0, 0, sw, sh),
    };

    let mut samples: Vec<(f32, f32, f32)> = Vec::with_capacity(20000);
    let mut y = ry0;
    while y < ry1 {
        let mut x = rx0;
        while x < rx1 {
            let si = y * sw + x;
            let r = cur_r[si];
            let g = cur_g[si];
            let b = cur_b[si];
            if rect.is_some() || !(r > 245.0 && g > 245.0 && b > 245.0) {
                samples.push((r, g, b));
            }
            x += 6;
        }
        y += 6;
    }
    if samples.len() < K {
        samples.clear();
        for y in ry0..ry1 {
            for x in rx0..rx1 {
                let si = y * sw + x;
                samples.push((cur_r[si], cur_g[si], cur_b[si]));
            }
        }
    }
    if samples.is_empty() {
        return;
    }

    // Deterministic luminance-sorted quantile init
    let mut sorted = samples.clone();
    sorted.sort_by(|a, b| {
        let la = 0.299 * a.0 + 0.587 * a.1 + 0.114 * a.2;
        let lb = 0.299 * b.0 + 0.587 * b.1 + 0.114 * b.2;
        la.partial_cmp(&lb).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut centroids = [(0.0f32, 0.0f32, 0.0f32); K];
    for c in 0..K {
        let idx = ((c * sorted.len()) / K).min(sorted.len() - 1);
        centroids[c] = sorted[idx];
    }

    for _iter in 0..12 {
        let mut sum_r = [0.0f64; K];
        let mut sum_g = [0.0f64; K];
        let mut sum_b = [0.0f64; K];
        let mut cnt = [0usize; K];
        for &(r, g, b) in &samples {
            let mut best_k = 0usize;
            let mut best_d = f32::MAX;
            for k in 0..K {
                let dr = r - centroids[k].0;
                let dg = g - centroids[k].1;
                let db = b - centroids[k].2;
                let d = dr * dr + dg * dg + db * db;
                if d < best_d {
                    best_d = d;
                    best_k = k;
                }
            }
            sum_r[best_k] += r as f64;
            sum_g[best_k] += g as f64;
            sum_b[best_k] += b as f64;
            cnt[best_k] += 1;
        }
        for k in 0..K {
            if cnt[k] > 0 {
                centroids[k] = (
                    (sum_r[k] / cnt[k] as f64) as f32,
                    (sum_g[k] / cnt[k] as f64) as f32,
                    (sum_b[k] / cnt[k] as f64) as f32,
                );
            }
        }
    }

    // Assign every sw x sh pixel to nearest centroid
    let mut labels = vec![0u8; sn];
    for i in 0..sn {
        let r = cur_r[i];
        let g = cur_g[i];
        let b = cur_b[i];
        let mut best_k = 0u8;
        let mut best_d = f32::MAX;
        for k in 0..K {
            let dr = r - centroids[k].0;
            let dg = g - centroids[k].1;
            let db = b - centroids[k].2;
            let d = dr * dr + dg * dg + db * db;
            if d < best_d {
                best_d = d;
                best_k = k as u8;
            }
        }
        labels[i] = best_k;
    }

    // 1 pass of 3x3 majority-mode filter to eliminate 1px speckles
    let mut clean_labels = labels.clone();
    for y in 1..(sh.saturating_sub(1)) {
        for x in 1..(sw.saturating_sub(1)) {
            let mut counts = [0u8; K];
            for dy in 0..3 {
                let row = (y + dy - 1) * sw;
                for dx in 0..3 {
                    counts[labels[row + x + dx - 1] as usize] += 1;
                }
            }
            let cur = labels[y * sw + x];
            let mut best = cur;
            let mut best_c = counts[cur as usize];
            for k in 0..K {
                if counts[k] > best_c {
                    best_c = counts[k];
                    best = k as u8;
                }
            }
            clean_labels[y * sw + x] = best;
        }
    }

    // 2x nearest-neighbor upsample back into RGBA buffer
    let cent_u8: Vec<[u8; 3]> = centroids
        .iter()
        .map(|&(r, g, b)| [
            js_round(r as f64).clamp(0, 255) as u8,
            js_round(g as f64).clamp(0, 255) as u8,
            js_round(b as f64).clamp(0, 255) as u8,
        ])
        .collect();
    for y in 0..h {
        let sy = (y / 2).min(sh - 1);
        let lrow = sy * sw;
        let drow = y * w;
        for x in 0..w {
            let sx = (x / 2).min(sw - 1);
            let rgb = cent_u8[clean_labels[lrow + sx] as usize];
            let o = (drow + x) * 4;
            data[o] = rgb[0];
            data[o + 1] = rgb[1];
            data[o + 2] = rgb[2];
            data[o + 3] = 255;
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 9 {
        eprintln!("Usage: convert_pbn_bin <raw_rgba_bin> <W> <output_id> <title> <artist> <out_json> <out_lines_rgba> <line_art_url> [worldW] [colorArtUrl] [inkMode] [bgMode] [preprocess]");
        process::exit(1);
    }

    let raw_bin_path = &args[1];
    let w: usize = args[2].parse().expect("Invalid W");
    let h: usize = w;
    let n: usize = w * h;
    let output_id = &args[3];
    let title = &args[4];
    let artist = &args[5];
    let out_json_path = &args[6];
    let out_lines_path = &args[7];
    let line_art_url = &args[8];
    let world_w: usize = if args.len() > 9 && !args[9].is_empty() {
        args[9].parse().expect("Invalid worldW")
    } else {
        w
    };
    let color_art_url: Option<&str> = if args.len() > 10 && !args[10].is_empty() {
        Some(&args[10])
    } else {
        None
    };
    let ink_mode: &str = if args.len() > 11 && !args[11].is_empty() {
        &args[11]
    } else {
        "standard"
    };
    let bg_mode: &str = if args.len() > 12 && !args[12].is_empty() {
        &args[12]
    } else {
        "white"
    };
    let preprocess: &str = if args.len() > 13 && !args[13].is_empty() {
        &args[13]
    } else {
        "none"
    };
    let use_thin_dark_ridge = ink_mode != "thick-ink";
    let bg_rect = parse_bg_rect(bg_mode, w, h);

    let scale_factor = w as f64 / world_w as f64;
    let inv_scale = world_w as f64 / w as f64;

    let mut data = fs::read(raw_bin_path).expect("Failed to read raw_rgba_bin");
    assert!(data.len() >= n * 4, "RGBA buffer too small");

    if preprocess == "painterly" {
        apply_painterly_preprocess(&mut data, w, h, bg_rect);
    }

    // --- Step 1: Detect Core Ink Linework ---
    let mut lum = vec![0.0f32; n];
    let mut chroma_arr = vec![0.0f32; n];
    for i in 0..n {
        let o = i * 4;
        let r = data[o] as f32;
        let g = data[o + 1] as f32;
        let b = data[o + 2] as f32;
        lum[i] = 0.299 * r + 0.587 * g + 0.114 * b;
        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        chroma_arr[i] = max_c - min_c;
    }

    let sat_stride = w + 1;
    let mut sat = vec![0.0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row_sum = 0.0f64;
        let src_row = y * w;
        let dst_row = (y + 1) * sat_stride;
        let prev_row = y * sat_stride;
        for x in 0..w {
            row_sum += lum[src_row + x] as f64;
            sat[dst_row + x + 1] = sat[prev_row + x + 1] + row_sum;
        }
    }

    let get_local_mean_lum = |x: usize, y: usize, rad: usize| -> f64 {
        let x0 = x.saturating_sub(rad);
        let y0 = y.saturating_sub(rad);
        let x1 = (x + rad).min(w - 1);
        let y1 = (y + rad).min(h - 1);
        let sum = sat[(y1 + 1) * sat_stride + (x1 + 1)]
            - sat[y0 * sat_stride + (x1 + 1)]
            - sat[(y1 + 1) * sat_stride + x0]
            + sat[y0 * sat_stride + x0];
        sum / (((x1 - x0 + 1) * (y1 - y0 + 1)) as f64)
    };

    let mut core_ink = vec![0u8; n];
    let mut ink_r: u64 = 0;
    let mut ink_g: u64 = 0;
    let mut ink_b: u64 = 0;
    let mut ink_count: u64 = 0;

    let local_mean_rad = (js_round(6.0 * scale_factor)).max(4) as usize;
    if ink_mode != "none" {
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let i = row + x;
                let lv = lum[i] as f64;
                let ch = chroma_arr[i] as f64;
                let local_mean = get_local_mean_lum(x, y, local_mean_rad);

                let (is_ink, sample_ink_color) = if ink_mode == "colored-ink" {
                    let is_solid_dark_ink = lv < 30.0 && ch < 48.0;
                    let is_dark_outline = lv < 85.0 && ch < 120.0 && (local_mean - lv) > 18.0;
                    let is_thin_dark_ridge = lv < 135.0 && ch < 140.0 && (local_mean - lv) > 30.0;
                    (is_solid_dark_ink || is_dark_outline || is_thin_dark_ridge, is_solid_dark_ink || is_dark_outline)
                } else {
                    let is_solid_dark_ink = lv < 26.0 && ch < 18.0;
                    let is_dark_outline = lv < 58.0 && ch < 45.0 && (local_mean - lv) > 16.0;
                    let is_thin_dark_ridge = use_thin_dark_ridge && lv < 112.0 && ch < 72.0 && (local_mean - lv) > 28.0;
                    (is_solid_dark_ink || is_dark_outline || is_thin_dark_ridge, is_solid_dark_ink)
                };

                if is_ink {
                    core_ink[i] = 1;
                    if sample_ink_color {
                        let o = i * 4;
                        ink_r += data[o] as u64;
                        ink_g += data[o + 1] as u64;
                        ink_b += data[o + 2] as u64;
                        ink_count += 1;
                    }
                }
            }
        }
    }

    let avg_ink_r: u8 = if ink_count > 0 { js_round(ink_r as f64 / ink_count as f64) as u8 } else { 28 };
    let avg_ink_g: u8 = if ink_count > 0 { js_round(ink_g as f64 / ink_count as f64) as u8 } else { 24 };
    let avg_ink_b: u8 = if ink_count > 0 { js_round(ink_b as f64 / ink_count as f64) as u8 } else { 22 };
    let avg_ink_lum = 0.299 * (avg_ink_r as f64) + 0.587 * (avg_ink_g as f64) + 0.114 * (avg_ink_b as f64);

    let mut lines_rgba = vec![0u8; n * 4];
    let mut is_ink_or_halo = vec![0u8; n];

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let i = row + x;
            let o = i * 4;
            if core_ink[i] != 0 {
                is_ink_or_halo[i] = 1;
                lines_rgba[o] = avg_ink_r;
                lines_rgba[o + 1] = avg_ink_g;
                lines_rgba[o + 2] = avg_ink_b;
                lines_rgba[o + 3] = 255;
                continue;
            }

            let mut touches_ink = false;
            let mut away_lum_sum = 0.0f64;
            let mut away_count = 0u32;
            let mut non_ink_lum_sum = 0.0f64;
            let mut non_ink_count = 0u32;

            for dy in -1isize..=1 {
                let ny = y as isize + dy;
                if ny < 0 || ny >= h as isize { continue; }
                for dx in -1isize..=1 {
                    if dx == 0 && dy == 0 { continue; }
                    let nx = x as isize + dx;
                    if nx < 0 || nx >= w as isize { continue; }
                    let ni = (ny as usize) * w + (nx as usize);
                    if core_ink[ni] != 0 {
                        touches_ink = true;
                        let ax = x as isize - dx;
                        let ay = y as isize - dy;
                        if ax >= 0 && ax < w as isize && ay >= 0 && ay < h as isize {
                            let ai = (ay as usize) * w + (ax as usize);
                            if core_ink[ai] == 0 {
                                away_lum_sum += lum[ai] as f64;
                                away_count += 1;
                            }
                        }
                    } else {
                        non_ink_lum_sum += lum[ni] as f64;
                        non_ink_count += 1;
                    }
                }
            }

            if touches_ink {
                is_ink_or_halo[i] = 1;
                let side_lum = if away_count > 0 {
                    away_lum_sum / away_count as f64
                } else if non_ink_count > 0 {
                    non_ink_lum_sum / non_ink_count as f64
                } else {
                    lum[i] as f64
                };
                let drop = side_lum - lum[i] as f64;
                if (lum[i] as f64) < 195.0 && drop > 6.0 {
                    let denom = (side_lum - avg_ink_lum).max(24.0);
                    let alpha = js_round((drop / denom) * 255.0).clamp(0, 255) as u8;
                    lines_rgba[o] = avg_ink_r;
                    lines_rgba[o + 1] = avg_ink_g;
                    lines_rgba[o + 2] = avg_ink_b;
                    lines_rgba[o + 3] = alpha;
                }
            }
        }
    }

    // --- Step 2: Exterior White Background Detection ---
    let mut is_exterior_bg = vec![0u8; n];
    let mut queue: Vec<usize> = Vec::with_capacity(n / 4);
    let mut q_head = 0usize;

    if let Some((rx0, ry0, rx1, ry1)) = bg_rect {
        for y in 0..h {
            let row = y * w;
            if y < ry0 || y >= ry1 {
                for x in 0..w {
                    is_exterior_bg[row + x] = 1;
                }
            } else {
                for x in 0..rx0 {
                    is_exterior_bg[row + x] = 1;
                }
                for x in rx1..w {
                    is_exterior_bg[row + x] = 1;
                }
            }
        }
    } else {
        let is_near_white = |idx: usize| -> bool {
            let o = idx * 4;
            data[o] > 235 && data[o + 1] > 235 && data[o + 2] > 235
        };

        for x in 0..w {
            let top = x;
            let bot = (h - 1) * w + x;
            if core_ink[top] == 0 && is_near_white(top) && is_exterior_bg[top] == 0 {
                is_exterior_bg[top] = 1;
                queue.push(top);
            }
            if core_ink[bot] == 0 && is_near_white(bot) && is_exterior_bg[bot] == 0 {
                is_exterior_bg[bot] = 1;
                queue.push(bot);
            }
        }
        for y in 0..h {
            let left = y * w;
            let right = y * w + (w - 1);
            if core_ink[left] == 0 && is_near_white(left) && is_exterior_bg[left] == 0 {
                is_exterior_bg[left] = 1;
                queue.push(left);
            }
            if core_ink[right] == 0 && is_near_white(right) && is_exterior_bg[right] == 0 {
                is_exterior_bg[right] = 1;
                queue.push(right);
            }
        }

        while q_head < queue.len() {
            let curr = queue[q_head];
            q_head += 1;
            let cx = curr % w;
            let cy = curr / w;
            if cx > 0 {
                let nb = curr - 1;
                if is_exterior_bg[nb] == 0 && core_ink[nb] == 0 && is_near_white(nb) {
                    is_exterior_bg[nb] = 1;
                    queue.push(nb);
                }
            }
            if cx + 1 < w {
                let nb = curr + 1;
                if is_exterior_bg[nb] == 0 && core_ink[nb] == 0 && is_near_white(nb) {
                    is_exterior_bg[nb] = 1;
                    queue.push(nb);
                }
            }
            if cy > 0 {
                let nb = curr - w;
                if is_exterior_bg[nb] == 0 && core_ink[nb] == 0 && is_near_white(nb) {
                    is_exterior_bg[nb] = 1;
                    queue.push(nb);
                }
            }
            if cy + 1 < h {
                let nb = curr + w;
                if is_exterior_bg[nb] == 0 && core_ink[nb] == 0 && is_near_white(nb) {
                    is_exterior_bg[nb] = 1;
                    queue.push(nb);
                }
            }
        }
    }

    // --- Step 3: Clean Interior Connected-Component Extraction ---
    let mut seed_map = vec![0i32; n];
    let mut comp_pixels: Vec<Vec<usize>> = vec![Vec::new()]; // 1-indexed by cid

    let mut smooth_r = vec![0u8; n];
    let mut smooth_g = vec![0u8; n];
    let mut smooth_b = vec![0u8; n];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let i = row + x;
            let o = i * 4;
            if is_ink_or_halo[i] != 0 || is_exterior_bg[i] != 0 || x == 0 || x == w - 1 || y == 0 || y == h - 1 {
                smooth_r[i] = data[o];
                smooth_g[i] = data[o + 1];
                smooth_b[i] = data[o + 2];
                continue;
            }
            let cr = data[o] as i32;
            let cg = data[o + 1] as i32;
            let cb = data[o + 2] as i32;
            let mut sr = cr * 2;
            let mut sg = cg * 2;
            let mut sb = cb * 2;
            let mut tw = 2;
            let nbs = [i - 1, i + 1, i - w, i + w];
            for &ni in &nbs {
                if is_ink_or_halo[ni] != 0 || is_exterior_bg[ni] != 0 { continue; }
                let no = ni * 4;
                let nr = data[no] as i32;
                let ng = data[no + 1] as i32;
                let nb = data[no + 2] as i32;
                let d2 = (cr - nr) * (cr - nr) + (cg - ng) * (cg - ng) + (cb - nb) * (cb - nb);
                if d2 < 1200 {
                    sr += nr;
                    sg += ng;
                    sb += nb;
                    tw += 1;
                }
            }
            smooth_r[i] = js_round(sr as f64 / tw as f64) as u8;
            smooth_g[i] = js_round(sg as f64 / tw as f64) as u8;
            smooth_b[i] = js_round(sb as f64 / tw as f64) as u8;
        }
    }

    let color_jump_sq: i32 = if preprocess == "painterly" { 18 * 18 } else { 38 * 38 };
    #[allow(non_snake_case)]
    let COLOR_JUMP_SQ: i32 = color_jump_sq;
    for i in 0..n {
        if is_ink_or_halo[i] != 0 || is_exterior_bg[i] != 0 || seed_map[i] != 0 {
            continue;
        }
        let cid = comp_pixels.len() as i32;
        let mut pix_list = Vec::new();
        queue.clear();
        seed_map[i] = cid;
        queue.push(i);
        q_head = 0;

        while q_head < queue.len() {
            let curr = queue[q_head];
            q_head += 1;
            pix_list.push(curr);
            let cx = curr % w;
            let cy = curr / w;
            let cr = smooth_r[curr] as i32;
            let cg = smooth_g[curr] as i32;
            let cb = smooth_b[curr] as i32;

            let mut try_push = |nb: usize| {
                if seed_map[nb] != 0 || is_ink_or_halo[nb] != 0 || is_exterior_bg[nb] != 0 {
                    return;
                }
                let dr = cr - smooth_r[nb] as i32;
                let dg = cg - smooth_g[nb] as i32;
                let db = cb - smooth_b[nb] as i32;
                if dr * dr + dg * dg + db * db <= COLOR_JUMP_SQ {
                    seed_map[nb] = cid;
                    queue.push(nb);
                }
            };
            if cx > 0 { try_push(curr - 1); }
            if cx + 1 < w { try_push(curr + 1); }
            if cy > 0 { try_push(curr - w); }
            if cy + 1 < h { try_push(curr + w); }
        }
        comp_pixels.push(pix_list);
    }

    // --- Step 3.5: CIELAB Tone-Zone Splitting ---
    if color_art_url.is_some() {
        let split_min_pixels = js_round(1200.0 * scale_factor * scale_factor) as usize;
        const SPLIT_MIN_LAB_STD: f64 = 10.5;
        let blur_rad = js_round(5.0 * scale_factor).max(3) as usize;
        let initial_len = comp_pixels.len();

        for cid in 1..initial_len {
            let pix_len = comp_pixels[cid].len();
            if pix_len < split_min_pixels {
                continue;
            }
            let pix = comp_pixels[cid].clone();

            let mut min_x = w;
            let mut min_y = h;
            let mut max_x = 0usize;
            let mut max_y = 0usize;
            for &p in &pix {
                let px = p % w;
                let py = p / w;
                if px < min_x { min_x = px; }
                if px > max_x { max_x = px; }
                if py < min_y { min_y = py; }
                if py > max_y { max_y = py; }
            }
            let bw = max_x - min_x + 1;
            let bh = max_y - min_y + 1;
            let b_size = bw * bh;

            let mut local_mask = vec![0u8; b_size];
            let mut cur_r = vec![0.0f32; b_size];
            let mut cur_g = vec![0.0f32; b_size];
            let mut cur_b = vec![0.0f32; b_size];
            let mut tmp_r = vec![0.0f32; b_size];
            let mut tmp_g = vec![0.0f32; b_size];
            let mut tmp_b = vec![0.0f32; b_size];

            for &p in &pix {
                let lx = (p % w) - min_x;
                let ly = (p / w) - min_y;
                let li = ly * bw + lx;
                let o = p * 4;
                local_mask[li] = 1;
                cur_r[li] = data[o] as f32;
                cur_g[li] = data[o + 1] as f32;
                cur_b[li] = data[o + 2] as f32;
            }

            let mut p_r = vec![0.0f32; bw + 1];
            let mut p_g = vec![0.0f32; bw + 1];
            let mut p_b = vec![0.0f32; bw + 1];
            let mut p_c = vec![0i32; bw + 1];
            let mut c_r = vec![0.0f32; bh + 1];
            let mut c_g = vec![0.0f32; bh + 1];
            let mut c_b = vec![0.0f32; bh + 1];
            let mut c_c = vec![0i32; bh + 1];

            for _pass in 0..2 {
                for y in 0..bh {
                    let row = y * bw;
                    p_r[0] = 0.0; p_g[0] = 0.0; p_b[0] = 0.0; p_c[0] = 0;
                    for x in 0..bw {
                        let li = row + x;
                        if local_mask[li] != 0 {
                            p_r[x + 1] = p_r[x] + cur_r[li];
                            p_g[x + 1] = p_g[x] + cur_g[li];
                            p_b[x + 1] = p_b[x] + cur_b[li];
                            p_c[x + 1] = p_c[x] + 1;
                        } else {
                            p_r[x + 1] = p_r[x];
                            p_g[x + 1] = p_g[x];
                            p_b[x + 1] = p_b[x];
                            p_c[x + 1] = p_c[x];
                        }
                    }
                    for x in 0..bw {
                        let li = row + x;
                        if local_mask[li] == 0 { continue; }
                        let x0 = x.saturating_sub(blur_rad);
                        let x1 = (x + blur_rad).min(bw - 1) + 1;
                        let cnt = (p_c[x1] - p_c[x0]) as f32;
                        tmp_r[li] = (p_r[x1] - p_r[x0]) / cnt;
                        tmp_g[li] = (p_g[x1] - p_g[x0]) / cnt;
                        tmp_b[li] = (p_b[x1] - p_b[x0]) / cnt;
                    }
                }

                for x in 0..bw {
                    c_r[0] = 0.0; c_g[0] = 0.0; c_b[0] = 0.0; c_c[0] = 0;
                    for y in 0..bh {
                        let li = y * bw + x;
                        if local_mask[li] != 0 {
                            c_r[y + 1] = c_r[y] + tmp_r[li];
                            c_g[y + 1] = c_g[y] + tmp_g[li];
                            c_b[y + 1] = c_b[y] + tmp_b[li];
                            c_c[y + 1] = c_c[y] + 1;
                        } else {
                            c_r[y + 1] = c_r[y];
                            c_g[y + 1] = c_g[y];
                            c_b[y + 1] = c_b[y];
                            c_c[y + 1] = c_c[y];
                        }
                    }
                    for y in 0..bh {
                        let li = y * bw + x;
                        if local_mask[li] == 0 { continue; }
                        let y0 = y.saturating_sub(blur_rad);
                        let y1 = (y + blur_rad).min(bh - 1) + 1;
                        let cnt = (c_c[y1] - c_c[y0]) as f32;
                        cur_r[li] = (c_r[y1] - c_r[y0]) / cnt;
                        cur_g[li] = (c_g[y1] - c_g[y0]) / cnt;
                        cur_b[li] = (c_b[y1] - c_b[y0]) / cnt;
                    }
                }
            }

            let n_pix = pix.len();
            let mut pix_l = vec![0.0f32; n_pix];
            let mut pix_a = vec![0.0f32; n_pix];
            let mut pix_b = vec![0.0f32; n_pix];
            let mut mean_l = 0.0f64;
            let mut mean_a = 0.0f64;
            let mut mean_b = 0.0f64;

            for (k, &p) in pix.iter().enumerate() {
                let lx = (p % w) - min_x;
                let ly = (p / w) - min_y;
                let li = ly * bw + lx;
                let lab = rgb_to_lab(cur_r[li] as f64, cur_g[li] as f64, cur_b[li] as f64);
                pix_l[k] = lab[0] as f32;
                pix_a[k] = lab[1] as f32;
                pix_b[k] = lab[2] as f32;
                mean_l += lab[0];
                mean_a += lab[1];
                mean_b += lab[2];
            }
            mean_l /= n_pix as f64;
            mean_a /= n_pix as f64;
            mean_b /= n_pix as f64;

            let mut sum_sq = 0.0f64;
            for k in 0..n_pix {
                let dl = pix_l[k] as f64 - mean_l;
                let da = pix_a[k] as f64 - mean_a;
                let db = pix_b[k] as f64 - mean_b;
                sum_sq += dl * dl + da * da + db * db;
            }
            let lab_std = (sum_sq / n_pix as f64).sqrt();
            if lab_std < SPLIT_MIN_LAB_STD {
                continue;
            }

            let k_by_spread = js_round(lab_std / 7.5) as usize;
            let k_by_area = (((n_pix as f64 / (1800.0 * scale_factor * scale_factor)).sqrt().floor() as usize) + 1).clamp(2, 7);
            let k_clusters = k_by_spread.min(k_by_area).clamp(2, 7);

            let sample_step = (n_pix / 2000).max(1);
            let mut c_l = vec![0.0f32; k_clusters];
            let mut c_a = vec![0.0f32; k_clusters];
            let mut c_b = vec![0.0f32; k_clusters];

            let mut best_idx = 0usize;
            let mut best_d = -1.0f64;
            let mut k = 0usize;
            while k < n_pix {
                let dl = pix_l[k] as f64 - mean_l;
                let da = pix_a[k] as f64 - mean_a;
                let db = pix_b[k] as f64 - mean_b;
                let d = dl * dl + da * da + db * db;
                if d > best_d { best_d = d; best_idx = k; }
                k += sample_step;
            }
            c_l[0] = pix_l[best_idx];
            c_a[0] = pix_a[best_idx];
            c_b[0] = pix_b[best_idx];

            for c in 1..k_clusters {
                let mut far_idx = 0usize;
                let mut far_dist = -1.0f64;
                let mut k = 0usize;
                while k < n_pix {
                    let mut min_dist = f64::INFINITY;
                    for j in 0..c {
                        let dl = (pix_l[k] - c_l[j]) as f64;
                        let da = (pix_a[k] - c_a[j]) as f64;
                        let db = (pix_b[k] - c_b[j]) as f64;
                        let d = dl * dl + da * da + db * db;
                        if d < min_dist { min_dist = d; }
                    }
                    if min_dist > far_dist { far_dist = min_dist; far_idx = k; }
                    k += sample_step;
                }
                c_l[c] = pix_l[far_idx];
                c_a[c] = pix_a[far_idx];
                c_b[c] = pix_b[far_idx];
            }

            let mut assign = vec![0u8; n_pix];
            let mut s_l = vec![0.0f64; k_clusters];
            let mut s_a = vec![0.0f64; k_clusters];
            let mut s_b = vec![0.0f64; k_clusters];
            let mut s_cnt = vec![0i32; k_clusters];

            for _iter in 0..10 {
                s_l.fill(0.0); s_a.fill(0.0); s_b.fill(0.0); s_cnt.fill(0);
                for k in 0..n_pix {
                    let l = pix_l[k];
                    let a = pix_a[k];
                    let b = pix_b[k];
                    let mut best_c = 0usize;
                    let mut min_d = f32::INFINITY;
                    for c in 0..k_clusters {
                        let dl = l - c_l[c];
                        let da = a - c_a[c];
                        let db = b - c_b[c];
                        let d = dl * dl + da * da + db * db;
                        if d < min_d { min_d = d; best_c = c; }
                    }
                    assign[k] = best_c as u8;
                    s_l[best_c] += l as f64;
                    s_a[best_c] += a as f64;
                    s_b[best_c] += b as f64;
                    s_cnt[best_c] += 1;
                }
                for c in 0..k_clusters {
                    if s_cnt[c] > 0 {
                        let cnt = s_cnt[c] as f64;
                        c_l[c] = (s_l[c] / cnt) as f32;
                        c_a[c] = (s_a[c] / cnt) as f32;
                        c_b[c] = (s_b[c] / cnt) as f32;
                    }
                }
            }

            let mut local_cluster = vec![0u8; b_size];
            for (k, &p) in pix.iter().enumerate() {
                let lx = (p % w) - min_x;
                let ly = (p / w) - min_y;
                local_cluster[ly * bw + lx] = assign[k] + 1;
            }
            let mut smoothed_cluster = local_cluster.clone();
            let mut votes = vec![0i32; k_clusters + 1];
            for &p in &pix {
                let lx = (p % w) - min_x;
                let ly = (p / w) - min_y;
                let li = ly * bw + lx;
                votes.fill(0);
                let mut best_c = local_cluster[li];
                let mut best_v = 0i32;
                let y0 = ly.saturating_sub(1);
                let y1 = (ly + 1).min(bh - 1);
                let x0 = lx.saturating_sub(1);
                let x1 = (lx + 1).min(bw - 1);
                for ny in y0..=y1 {
                    let nrow = ny * bw;
                    for nx in x0..=x1 {
                        let c = local_cluster[nrow + nx];
                        if c > 0 {
                            votes[c as usize] += 1;
                            let v = votes[c as usize];
                            if v > best_v { best_v = v; best_c = c; }
                        }
                    }
                }
                smoothed_cluster[li] = best_c;
            }

            let mut local_visited = vec![0u8; b_size];
            let mut sub_comps: Vec<Vec<usize>> = Vec::new();
            for &p in &pix {
                let lx = (p % w) - min_x;
                let ly = (p / w) - min_y;
                let li = ly * bw + lx;
                if local_visited[li] != 0 { continue; }
                let target_c = smoothed_cluster[li];
                let mut sub_pix = Vec::new();
                queue.clear();
                local_visited[li] = 1;
                queue.push(li);
                q_head = 0;

                while q_head < queue.len() {
                    let cur_li = queue[q_head];
                    q_head += 1;
                    let clx = cur_li % bw;
                    let cly = cur_li / bw;
                    sub_pix.push((cly + min_y) * w + (clx + min_x));

                    if clx > 0 {
                        let nb = cur_li - 1;
                        if local_visited[nb] == 0 && smoothed_cluster[nb] == target_c {
                            local_visited[nb] = 1; queue.push(nb);
                        }
                    }
                    if clx + 1 < bw {
                        let nb = cur_li + 1;
                        if local_visited[nb] == 0 && smoothed_cluster[nb] == target_c {
                            local_visited[nb] = 1; queue.push(nb);
                        }
                    }
                    if cly > 0 {
                        let nb = cur_li - bw;
                        if local_visited[nb] == 0 && smoothed_cluster[nb] == target_c {
                            local_visited[nb] = 1; queue.push(nb);
                        }
                    }
                    if cly + 1 < bh {
                        let nb = cur_li + bw;
                        if local_visited[nb] == 0 && smoothed_cluster[nb] == target_c {
                            local_visited[nb] = 1; queue.push(nb);
                        }
                    }
                }
                sub_comps.push(sub_pix);
            }

            if sub_comps.len() > 1 {
                comp_pixels[cid].clear();
                for sub_pix in sub_comps {
                    let new_cid = comp_pixels.len() as i32;
                    for &sp in &sub_pix {
                        seed_map[sp] = new_cid;
                    }
                    comp_pixels.push(sub_pix);
                }
            }
        }
    }

    // --- Step 4: Filter Tiny Noise ---
    let min_region_pixels = js_round(42.0 * scale_factor * scale_factor) as usize;
    let min_enclosed_pixels = js_round(14.0 * scale_factor * scale_factor) as usize;
    let total_cids = comp_pixels.len();
    let mut is_valid_cid = vec![false; total_cids];
    let mut tiny_cids: Vec<usize> = Vec::new();

    for cid in 1..total_cids {
        let len = comp_pixels[cid].len();
        if len == 0 { continue; } // cleared by Step 3.5 split
        if len >= min_region_pixels {
            is_valid_cid[cid] = true;
        } else {
            tiny_cids.push(cid);
            for &p in &comp_pixels[cid] {
                seed_map[p] = 0;
            }
        }
    }

    // --- Step 5: Voronoi / Multi-Source BFS Expansion ---
    let mut label_map = seed_map.clone();
    let mut visible_map = vec![0i32; n];
    let mut dist_steps = vec![0u8; n];

    queue.clear();
    for i in 0..n {
        if label_map[i] > 0 {
            queue.push(i);
            dist_steps[i] = 1;
            if core_ink[i] == 0 {
                visible_map[i] = label_map[i];
            }
        }
    }

    let run_pass_a_bfs = |queue: &mut Vec<usize>, q_head: &mut usize, label_map: &mut [i32], visible_map: &mut [i32]| {
        while *q_head < queue.len() {
            let curr = queue[*q_head];
            *q_head += 1;
            let cid = label_map[curr];
            let cx = curr % w;
            let cy = curr / w;
            let mut expand = |nb: usize| {
                if label_map[nb] != 0 || is_exterior_bg[nb] != 0 || core_ink[nb] != 0 {
                    return;
                }
                label_map[nb] = cid;
                visible_map[nb] = cid;
                queue.push(nb);
            };
            if cx > 0 { expand(curr - 1); }
            if cx + 1 < w { expand(curr + 1); }
            if cy > 0 { expand(curr - w); }
            if cy + 1 < h { expand(curr + w); }
        }
    };

    q_head = 0;
    run_pass_a_bfs(&mut queue, &mut q_head, &mut label_map, &mut visible_map);

    // Pass A2
    queue.clear();
    q_head = 0;
    let mut still_tiny_enclosed: Vec<usize> = Vec::new();
    for &cid in &tiny_cids {
        let first_p = comp_pixels[cid][0];
        if label_map[first_p] != 0 { continue; }
        if comp_pixels[cid].len() >= min_enclosed_pixels {
            is_valid_cid[cid] = true;
            for &p in &comp_pixels[cid] {
                seed_map[p] = cid as i32;
                label_map[p] = cid as i32;
                if core_ink[p] == 0 {
                    visible_map[p] = cid as i32;
                }
                queue.push(p);
            }
        } else {
            still_tiny_enclosed.push(cid);
        }
    }
    if !queue.is_empty() {
        run_pass_a_bfs(&mut queue, &mut q_head, &mut label_map, &mut visible_map);
    }

    let max_bridge_dist = js_round(14.0 * scale_factor) as i32;
    let mut bridge_visited = vec![0i32; n];
    let mut bridge_run_id = 0i32;

    for &cid in &still_tiny_enclosed {
        let pix = &comp_pixels[cid];
        if label_map[pix[0]] != 0 { continue; }

        if color_art_url.is_some() {
            bridge_run_id += 1;
            let mut b_queue: Vec<usize> = Vec::with_capacity(pix.len() * 2);
            let mut b_dist: Vec<i32> = Vec::with_capacity(pix.len() * 2);
            let mut b_parent: Vec<isize> = Vec::with_capacity(pix.len() * 2);
            for &p in pix {
                bridge_visited[p] = bridge_run_id;
                b_queue.push(p);
                b_dist.push(0);
                b_parent.push(-1);
            }
            let mut nearest_cid = 0i32;
            let mut hit_idx: isize = -1;
            let mut b_head = 0usize;
            while b_head < b_queue.len() {
                let curr = b_queue[b_head];
                let d = b_dist[b_head];
                let cur_idx = b_head as isize;
                b_head += 1;
                if d > 0 && label_map[curr] > 0 {
                    nearest_cid = label_map[curr];
                    hit_idx = cur_idx;
                    break;
                }
                if d >= max_bridge_dist { continue; }
                let cx = curr % w;
                let cy = curr / w;
                let mut try_step = |nb: usize| {
                    if bridge_visited[nb] == bridge_run_id || is_exterior_bg[nb] != 0 { return; }
                    bridge_visited[nb] = bridge_run_id;
                    b_queue.push(nb);
                    b_dist.push(d + 1);
                    b_parent.push(cur_idx);
                };
                if cx > 0 { try_step(curr - 1); }
                if cx + 1 < w { try_step(curr + 1); }
                if cy > 0 { try_step(curr - w); }
                if cy + 1 < h { try_step(curr + w); }
            }

            if nearest_cid > 0 {
                let mut walk = b_parent[hit_idx as usize];
                while walk >= 0 {
                    let wp = b_queue[walk as usize];
                    if label_map[wp] == 0 { label_map[wp] = nearest_cid; }
                    walk = b_parent[walk as usize];
                }
                queue.clear();
                q_head = 0;
                for &p in pix {
                    if label_map[p] == 0 {
                        label_map[p] = nearest_cid;
                        queue.push(p);
                    }
                }
                while q_head < queue.len() {
                    let curr = queue[q_head];
                    q_head += 1;
                    let cx = curr % w;
                    let cy = curr / w;
                    let mut try_pocket = |nb: usize| {
                        if label_map[nb] != 0 || is_exterior_bg[nb] != 0 || core_ink[nb] != 0 { return; }
                        label_map[nb] = nearest_cid;
                        queue.push(nb);
                    };
                    if cx > 0 { try_pocket(curr - 1); }
                    if cx + 1 < w { try_pocket(curr + 1); }
                    if cy > 0 { try_pocket(curr - w); }
                    if cy + 1 < h { try_pocket(curr + w); }
                }
                continue;
            }
        }

        let mut sum_r = 0u64;
        let mut sum_g = 0u64;
        let mut sum_b = 0u64;
        let mut sum_lum = 0.0f64;
        let mut sum_chroma = 0.0f64;
        for &p in pix {
            let o = p * 4;
            sum_r += data[o] as u64;
            sum_g += data[o + 1] as u64;
            sum_b += data[o + 2] as u64;
            sum_lum += lum[p] as f64;
            sum_chroma += chroma_arr[p] as f64;
        }
        let pn = pix.len() as f64;
        let avg_lum = sum_lum / pn;
        let avg_chroma = sum_chroma / pn;
        let mut dark_border = 0u32;
        let mut border_total = 0u32;
        for &p in pix {
            let px = p % w;
            let py = p / w;
            let nbs = [
                if px > 0 { Some(p - 1) } else { None },
                if px + 1 < w { Some(p + 1) } else { None },
                if py > 0 { Some(p - w) } else { None },
                if py + 1 < h { Some(p + w) } else { None },
            ];
            for nb_opt in nbs {
                if let Some(nb) = nb_opt {
                    if core_ink[nb] != 0 {
                        border_total += 1;
                        if (lum[nb] as f64) < 45.0 { dark_border += 1; }
                    }
                }
            }
        }
        let is_eye_sparkle = avg_lum > 232.0 && avg_chroma < 18.0 && border_total > 0 && (dark_border as f64 / border_total as f64) > 0.85;
        let fill_r = if is_eye_sparkle { 255.0 } else { js_round(sum_r as f64 / pn) as f64 };
        let fill_g = if is_eye_sparkle { 255.0 } else { js_round(sum_g as f64 / pn) as f64 };
        let fill_b = if is_eye_sparkle { 255.0 } else { js_round(sum_b as f64 / pn) as f64 };

        queue.clear();
        q_head = 0;
        for &p in pix {
            if label_map[p] == 0 {
                label_map[p] = -1;
                queue.push(p);
            }
        }
        while q_head < queue.len() {
            let curr = queue[q_head];
            q_head += 1;
            let o = curr * 4;
            if lines_rgba[o + 3] < 255 {
                let a = lines_rgba[o + 3] as f64 / 255.0;
                lines_rgba[o] = js_round(lines_rgba[o] as f64 * a + fill_r * (1.0 - a)) as u8;
                lines_rgba[o + 1] = js_round(lines_rgba[o + 1] as f64 * a + fill_g * (1.0 - a)) as u8;
                lines_rgba[o + 2] = js_round(lines_rgba[o + 2] as f64 * a + fill_b * (1.0 - a)) as u8;
                lines_rgba[o + 3] = 255;
            }
            let cx = curr % w;
            let cy = curr / w;
            let mut try_pocket = |nb: usize| {
                if label_map[nb] != 0 || is_exterior_bg[nb] != 0 || core_ink[nb] != 0 { return; }
                label_map[nb] = -1;
                queue.push(nb);
            };
            if cx > 0 { try_pocket(curr - 1); }
            if cx + 1 < w { try_pocket(curr + 1); }
            if cy > 0 { try_pocket(curr - w); }
            if cy + 1 < h { try_pocket(curr + w); }
        }
    }

    for v in &mut label_map {
        if *v < 0 { *v = 0; }
    }

    // --- Step 6: Compute Pure Median RGB ---
    let mut comp_color: Vec<[u8; 3]> = vec![[0, 0, 0]; total_cids];
    let mut hist_r = [0i32; 256];
    let mut hist_g = [0i32; 256];
    let mut hist_b = [0i32; 256];
    let median_from_hist = |hist: &[i32; 256], target: i32| -> u8 {
        let mut acc = 0;
        for v in 0..256 {
            acc += hist[v];
            if acc > target { return v as u8; }
        }
        0
    };
    let mut valid_cids: Vec<usize> = Vec::new();
    for cid in 1..total_cids {
        if !is_valid_cid[cid] { continue; }
        valid_cids.push(cid);
        let pix = &comp_pixels[cid];
        hist_r.fill(0); hist_g.fill(0); hist_b.fill(0);
        for &p in pix {
            let o = p * 4;
            hist_r[data[o] as usize] += 1;
            hist_g[data[o + 1] as usize] += 1;
            hist_b[data[o + 2] as usize] += 1;
        }
        let mid = (pix.len() >> 1) as i32;
        comp_color[cid] = [
            median_from_hist(&hist_r, mid),
            median_from_hist(&hist_g, mid),
            median_from_hist(&hist_b, mid),
        ];
    }

    // Pass B: Expand up to 3 world px underneath core_ink
    let under_ink_px = js_round(3.0 * scale_factor).max(3) as u8;
    queue.clear();
    q_head = 0;
    dist_steps.fill(0);
    for i in 0..n {
        if label_map[i] > 0 {
            let cx = i % w;
            let cy = i / w;
            let touches = (cx > 0 && core_ink[i - 1] != 0)
                || (cx + 1 < w && core_ink[i + 1] != 0)
                || (cy > 0 && core_ink[i - w] != 0)
                || (cy + 1 < h && core_ink[i + w] != 0);
            if touches {
                queue.push(i);
                dist_steps[i] = 1;
            }
        }
    }
    while q_head < queue.len() {
        let curr = queue[q_head];
        q_head += 1;
        let d = dist_steps[curr];
        if d > under_ink_px { continue; }
        let cid = label_map[curr];
        let cx = curr % w;
        let cy = curr / w;
        let mut expand_ink = |nb: usize| {
            if label_map[nb] != 0 || core_ink[nb] == 0 { return; }
            label_map[nb] = cid;
            dist_steps[nb] = d + 1;
            queue.push(nb);
        };
        if cx > 0 { expand_ink(curr - 1); }
        if cx + 1 < w { expand_ink(curr + 1); }
        if cy > 0 { expand_ink(curr - w); }
        if cy + 1 < h { expand_ink(curr + w); }
    }

    // --- Step 7: Natural Palette Merging in CIELAB ---
    struct Cluster {
        r: u8,
        g: u8,
        b: u8,
        lab: [f64; 3],
        weight: usize,
        cids: Vec<usize>,
    }
    let mut clusters: Vec<Cluster> = valid_cids
        .iter()
        .map(|&cid| {
            let rgb = comp_color[cid];
            Cluster {
                r: rgb[0],
                g: rgb[1],
                b: rgb[2],
                lab: rgb_to_lab(rgb[0] as f64, rgb[1] as f64, rgb[2] as f64),
                weight: comp_pixels[cid].len(),
                cids: vec![cid],
            }
        })
        .collect();

    let region_count = valid_cids.len();
    let merge_delta_e = if region_count >= 250 { 8.0 } else if region_count >= 150 { 9.5 } else { 11.0 };
    let max_colors = if region_count >= 250 { 42 } else if region_count >= 150 { 32 } else { 26 };
    let m = clusters.len();
    let mut dist_mat = vec![0.0f64; m * m];
    for i in 0..m {
        for j in (i + 1)..m {
            let d = lab_dist(&clusters[i].lab, &clusters[j].lab);
            dist_mat[i * m + j] = d;
            dist_mat[j * m + i] = d;
        }
    }
    let mut active_idx: Vec<usize> = (0..m).collect();
    while active_idx.len() > 1 {
        let mut best_dist = f64::INFINITY;
        let mut bi_pos = 0usize;
        let mut bj_pos = 0usize;
        for p in 0..active_idx.len() {
            let i = active_idx[p];
            let row = i * m;
            for q in (p + 1)..active_idx.len() {
                let d = dist_mat[row + active_idx[q]];
                if d < best_dist {
                    best_dist = d;
                    bi_pos = p;
                    bj_pos = q;
                }
            }
        }
        if best_dist > merge_delta_e && active_idx.len() <= max_colors {
            break;
        }
        let i = active_idx[bi_pos];
        let j = active_idx[bj_pos];
        let b_r = clusters[j].r as usize;
        let b_g = clusters[j].g as usize;
        let b_b = clusters[j].b as usize;
        let b_w = clusters[j].weight;
        let b_cids = std::mem::take(&mut clusters[j].cids);

        let a = &mut clusters[i];
        let tot = a.weight + b_w;
        a.r = js_round(((a.r as usize * a.weight + b_r * b_w) as f64) / tot as f64) as u8;
        a.g = js_round(((a.g as usize * a.weight + b_g * b_w) as f64) / tot as f64) as u8;
        a.b = js_round(((a.b as usize * a.weight + b_b * b_w) as f64) / tot as f64) as u8;
        a.lab = rgb_to_lab(a.r as f64, a.g as f64, a.b as f64);
        a.weight = tot;
        a.cids.extend(b_cids);
        active_idx.remove(bj_pos);

        let a_lab = clusters[i].lab;
        for &k in &active_idx {
            if k == i { continue; }
            let d = lab_dist(&a_lab, &clusters[k].lab);
            dist_mat[i * m + k] = d;
            dist_mat[k * m + i] = d;
        }
    }

    let mut final_clusters: Vec<Cluster> = Vec::with_capacity(active_idx.len());
    // Move clusters out safely using Option
    let mut opt_clusters: Vec<Option<Cluster>> = clusters.into_iter().map(Some).collect();
    for idx in active_idx {
        if let Some(c) = opt_clusters[idx].take() {
            final_clusters.push(c);
        }
    }
    final_clusters.sort_by(|a, b| {
        let la = 0.299 * a.r as f64 + 0.587 * a.g as f64 + 0.114 * a.b as f64;
        let lb = 0.299 * b.r as f64 + 0.587 * b.g as f64 + 0.114 * b.b as f64;
        lb.partial_cmp(&la).unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut cid_to_palette_idx = vec![0usize; total_cids];
    struct PalEntry {
        number: usize,
        hex: String,
        total_count: usize,
    }
    let mut palette: Vec<PalEntry> = final_clusters
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            for &cid in &c.cids {
                cid_to_palette_idx[cid] = idx;
            }
            PalEntry {
                number: idx + 1,
                hex: rgb_to_hex(c.r, c.g, c.b),
                total_count: 0,
            }
        })
        .collect();

    // --- Step 8: Exact Pole-of-Inaccessibility ---
    let mut dist_to_edge = vec![0i32; n];
    queue.clear();
    q_head = 0;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let i = row + x;
            let cid = visible_map[i];
            if cid == 0 { continue; }
            if x == 0 || x == w - 1 || y == 0 || y == h - 1
                || visible_map[i - 1] != cid
                || visible_map[i + 1] != cid
                || visible_map[i - w] != cid
                || visible_map[i + w] != cid
            {
                dist_to_edge[i] = 1;
                queue.push(i);
            }
        }
    }
    while q_head < queue.len() {
        let curr = queue[q_head];
        q_head += 1;
        let d = dist_to_edge[curr];
        let cid = visible_map[curr];
        let cx = curr % w;
        let cy = curr / w;
        if cx > 0 && dist_to_edge[curr - 1] == 0 && visible_map[curr - 1] == cid {
            dist_to_edge[curr - 1] = d + 1; queue.push(curr - 1);
        }
        if cx + 1 < w && dist_to_edge[curr + 1] == 0 && visible_map[curr + 1] == cid {
            dist_to_edge[curr + 1] = d + 1; queue.push(curr + 1);
        }
        if cy > 0 && dist_to_edge[curr - w] == 0 && visible_map[curr - w] == cid {
            dist_to_edge[curr - w] = d + 1; queue.push(curr - w);
        }
        if cy + 1 < h && dist_to_edge[curr + w] == 0 && visible_map[curr + w] == cid {
            dist_to_edge[curr + w] = d + 1; queue.push(curr + w);
        }
    }

    let mut visible_pixels_by_cid: Vec<Vec<usize>> = vec![Vec::new(); total_cids];
    let mut expanded_pixels_by_cid: Vec<Vec<usize>> = vec![Vec::new(); total_cids];
    for i in 0..n {
        let vc = visible_map[i];
        if vc > 0 {
            visible_pixels_by_cid[vc as usize].push(i);
        }
        let ec = label_map[i];
        if ec > 0 {
            expanded_pixels_by_cid[ec as usize].push(i);
        }
    }

    let compute_label_pos = |cid: usize| -> (f64, f64, f64) {
        let pix = if !visible_pixels_by_cid[cid].is_empty() {
            &visible_pixels_by_cid[cid]
        } else {
            &expanded_pixels_by_cid[cid]
        };
        if pix.is_empty() {
            return (0.0, 0.0, 2.0);
        }
        let mut max_d = 1i32;
        for &p in pix {
            if dist_to_edge[p] > max_d { max_d = dist_to_edge[p]; }
        }
        let core_thresh = if max_d >= 4 { max_d - 1 } else { max_d };
        let mut sum_x = 0.0f64;
        let mut sum_y = 0.0f64;
        let mut w_sum = 0.0f64;
        for &p in pix {
            let d = dist_to_edge[p];
            if d >= core_thresh {
                let wt = (d as f64) * (d as f64);
                sum_x += (p % w) as f64 * wt;
                sum_y += (p / w) as f64 * wt;
                w_sum += wt;
            }
        }
        let mean_x = if w_sum > 0.0 { sum_x / w_sum } else { (pix[0] % w) as f64 };
        let mean_y = if w_sum > 0.0 { sum_y / w_sum } else { (pix[0] / w) as f64 };

        let mut best_p = pix[0];
        let mut best_score = f64::NEG_INFINITY;
        for &p in pix {
            let d = dist_to_edge[p];
            if d < core_thresh { continue; }
            let px = (p % w) as f64;
            let py = (p / w) as f64;
            let score = (d as f64) * 100.0 - ((px - mean_x).powi(2) + (py - mean_y).powi(2)).sqrt();
            if score > best_score {
                best_score = score;
                best_p = p;
            }
        }
        let lx = js_round((((best_p % w) as f64) + 0.5) * inv_scale * 10.0) as f64 / 10.0;
        let ly = js_round((((best_p / w) as f64) + 0.5) * inv_scale * 10.0) as f64 / 10.0;
        let lr = (js_round((max_d as f64) * inv_scale * 10.0) as f64 / 10.0).max(2.0);
        (lx, ly, lr)
    };

    // --- Step 9: Exact Crack-Code Boundary Tracing ---
    let stride = w + 1;
    let hole_area_thresh = 25.0 * scale_factor * scale_factor;

    let trace_region_loops = |cid: usize| -> (Option<Vec<Pt>>, Vec<Vec<Pt>>) {
        let pix = &expanded_pixels_by_cid[cid];
        if pix.is_empty() {
            return (None, Vec::new());
        }
        let cid_i32 = cid as i32;
        let mut edge_map: HashMap<usize, Vec<usize>> = HashMap::with_capacity(pix.len() / 2);
        let mut start_keys: Vec<usize> = Vec::new();

        let mut add_edge = |x0: usize, y0: usize, x1: usize, y1: usize| {
            let k = y0 * stride + x0;
            let v = y1 * stride + x1;
            edge_map.entry(k).or_insert_with(|| {
                start_keys.push(k);
                Vec::with_capacity(2)
            }).push(v);
        };

        for &p in pix {
            let x = p % w;
            let y = p / w;
            if y == 0 || label_map[p - w] != cid_i32 { add_edge(x, y, x + 1, y); }
            if x + 1 == w || label_map[p + 1] != cid_i32 { add_edge(x + 1, y, x + 1, y + 1); }
            if y + 1 == h || label_map[p + w] != cid_i32 { add_edge(x + 1, y + 1, x, y + 1); }
            if x == 0 || label_map[p - 1] != cid_i32 { add_edge(x, y + 1, x, y); }
        }

        let mut loops: Vec<Vec<Pt>> = Vec::new();
        for start_key in start_keys {
            loop {
                let has_more = edge_map.get(&start_key).map_or(false, |v| !v.is_empty());
                if !has_more { break; }

                let mut lp: Vec<Pt> = Vec::new();
                let mut curr = start_key;
                let mut prev_x: isize = -1;
                let mut prev_y: isize = -1;
                let mut safety = 0usize;
                while safety < 200_000 {
                    safety += 1;
                    let cx = curr % stride;
                    let cy = curr / stride;
                    lp.push(Pt { x: cx as f64, y: cy as f64 });

                    let list = match edge_map.get_mut(&curr) {
                        Some(l) if !l.is_empty() => l,
                        _ => break,
                    };
                    let mut chosen_idx = 0usize;
                    if list.len() > 1 && prev_x != -1 {
                        let in_dx = cx as isize - prev_x;
                        let in_dy = cy as isize - prev_y;
                        let rx = -in_dy;
                        let ry = in_dx;
                        for (j, &nv) in list.iter().enumerate() {
                            let nx = (nv % stride) as isize;
                            let ny = (nv / stride) as isize;
                            if nx - (cx as isize) == rx && ny - (cy as isize) == ry {
                                chosen_idx = j;
                                break;
                            }
                        }
                    }
                    let next = list.remove(chosen_idx);
                    prev_x = cx as isize;
                    prev_y = cy as isize;
                    curr = next;
                    if curr == start_key { break; }
                }
                if lp.len() >= 4 {
                    loops.push(lp);
                }
            }
        }

        let mut outer_idx: Option<usize> = None;
        let mut max_abs_area = -1.0f64;
        for (idx, lp) in loops.iter().enumerate() {
            let area = signed_area(lp);
            if area > max_abs_area {
                max_abs_area = area;
                outer_idx = Some(idx);
            }
        }

        let mut holes = Vec::new();
        for (idx, lp) in loops.iter().enumerate() {
            if Some(idx) == outer_idx { continue; }
            let area = signed_area(lp);
            if area < -hole_area_thresh {
                holes.push(smooth_and_simplify_loop(lp, scale_factor, inv_scale));
            }
        }
        let outer = outer_idx.map(|i| smooth_and_simplify_loop(&loops[i], scale_factor, inv_scale));
        (outer, holes)
    };

    // --- Step 10: Assemble Final Regions ---
    struct CandRegion {
        bbox_area: f64,
        point_count: usize,
        palette_idx: usize,
        polygon: Vec<Pt>,
        holes: Vec<Vec<Pt>>,
        cx: f64,
        cy: f64,
        label_radius: f64,
    }
    let mut candidate_regions: Vec<CandRegion> = Vec::with_capacity(valid_cids.len());
    for &cid in &valid_cids {
        let (outer_opt, holes) = trace_region_loops(cid);
        let polygon = match outer_opt {
            Some(p) if p.len() >= 3 => p,
            _ => continue,
        };
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for pt in &polygon {
            if pt.x < min_x { min_x = pt.x; }
            if pt.x > max_x { max_x = pt.x; }
            if pt.y < min_y { min_y = pt.y; }
            if pt.y > max_y { max_y = pt.y; }
        }
        let bbox_area = (max_x - min_x) * (max_y - min_y);
        let (cx, cy, label_radius) = compute_label_pos(cid);
        let p_idx = cid_to_palette_idx[cid];
        candidate_regions.push(CandRegion {
            bbox_area,
            point_count: expanded_pixels_by_cid[cid].len(),
            palette_idx: p_idx,
            polygon,
            holes,
            cx,
            cy,
            label_radius,
        });
    }

    candidate_regions.sort_by(|a, b| {
        b.bbox_area
            .partial_cmp(&a.bbox_area)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.point_count.cmp(&a.point_count))
    });

    for r in &candidate_regions {
        palette[r.palette_idx].total_count += 1;
    }

    // Active palette & renumbering
    let mut active_palette: Vec<&PalEntry> = Vec::new();
    let mut num_remap: HashMap<usize, usize> = HashMap::new();
    for p in &palette {
        if p.total_count > 0 {
            let new_num = active_palette.len() + 1;
            num_remap.insert(p.number, new_num);
            active_palette.push(p);
        }
    }

    // Write JSON directly via BufWriter
    let json_file = File::create(out_json_path).expect("Failed to create out_json");
    let mut out = BufWriter::with_capacity(256 * 1024, json_file);

    out.write_all(b"{\"id\":").unwrap();
    write_json_str(&mut out, output_id).unwrap();
    out.write_all(b",\"title\":").unwrap();
    write_json_str(&mut out, title).unwrap();
    out.write_all(b",\"artist\":").unwrap();
    write_json_str(&mut out, artist).unwrap();
    write!(out, ",\"category\":\"classic\",\"width\":{},\"height\":{},\"line_art_url\":", world_w, world_w).unwrap();
    write_json_str(&mut out, line_art_url).unwrap();
    if let Some(ca) = color_art_url {
        out.write_all(b",\"color_art_url\":").unwrap();
        write_json_str(&mut out, ca).unwrap();
    }

    out.write_all(b",\"palette\":[").unwrap();
    for (idx, p) in active_palette.iter().enumerate() {
        if idx > 0 { out.write_all(b",").unwrap(); }
        let num = idx + 1;
        write!(
            out,
            "{{\"number\":{},\"hex\":\"{}\",\"name\":\"Color #{}\",\"total_count\":{},\"filled_count\":0,\"is_completed\":false}}",
            num, p.hex, num, p.total_count
        ).unwrap();
    }

    out.write_all(b"],\"regions\":[").unwrap();
    for (idx, r) in candidate_regions.iter().enumerate() {
        if idx > 0 { out.write_all(b",").unwrap(); }
        let pal = &palette[r.palette_idx];
        let num = *num_remap.get(&pal.number).unwrap_or(&pal.number);
        write!(out, "{{\"id\":{},\"number\":{},\"polygon\":[", idx, num).unwrap();
        for (pi, pt) in r.polygon.iter().enumerate() {
            if pi > 0 { out.write_all(b",").unwrap(); }
            out.write_all(b"{\"x\":").unwrap();
            write_num(&mut out, pt.x).unwrap();
            out.write_all(b",\"y\":").unwrap();
            write_num(&mut out, pt.y).unwrap();
            out.write_all(b"}").unwrap();
        }
        out.write_all(b"],\"centroid\":{\"x\":").unwrap();
        write_num(&mut out, r.cx).unwrap();
        out.write_all(b",\"y\":").unwrap();
        write_num(&mut out, r.cy).unwrap();
        out.write_all(b"},\"label_radius\":").unwrap();
        write_num(&mut out, r.label_radius).unwrap();
        write!(out, ",\"color_hex\":\"{}\",\"is_filled\":false,\"fill_anim\":0", pal.hex).unwrap();
        if !r.holes.is_empty() {
            out.write_all(b",\"holes\":[").unwrap();
            for (hi, hole) in r.holes.iter().enumerate() {
                if hi > 0 { out.write_all(b",").unwrap(); }
                out.write_all(b"[").unwrap();
                for (pi, pt) in hole.iter().enumerate() {
                    if pi > 0 { out.write_all(b",").unwrap(); }
                    out.write_all(b"{\"x\":").unwrap();
                    write_num(&mut out, pt.x).unwrap();
                    out.write_all(b",\"y\":").unwrap();
                    write_num(&mut out, pt.y).unwrap();
                    out.write_all(b"}").unwrap();
                }
                out.write_all(b"]").unwrap();
            }
            out.write_all(b"]").unwrap();
        }
        out.write_all(b"}").unwrap();
    }
    out.write_all(b"]}").unwrap();
    out.flush().unwrap();

    fs::write(out_lines_path, &lines_rgba).expect("Failed to write out_lines_rgba");
    println!("  [Line-Preserving PBN] {}: {} regions, {} colors", output_id, candidate_regions.len(), active_palette.len());
}
