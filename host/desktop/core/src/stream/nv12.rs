//! Fast BGRA (DXGI Desktop Duplication) to NV12 (Media Foundation encoder)
//! conversion.
//!
//! The conversion uses BT.709 limited-range coefficients (studio / video
//! range), which is what H.264 decoders expect. Chroma is averaged over each
//! 2x2 block to avoid aliasing on text and thin window borders.

/// Converts a BGRA8 image (`width` x `height` pixels, top-down) with the given
/// source row pitch into tightly packed NV12 (Y plane followed by interleaved
/// UV plane). Dimensions are rounded down to even values because NV12 chroma
/// is subsampled 2x2. Returns the number of bytes written into `out`.
pub fn bgra_to_nv12(
    bgra: &[u8],
    src_pitch: usize,
    width: usize,
    height: usize,
    out: &mut Vec<u8>,
) -> usize {
    let width = width & !1;
    let height = height & !1;
    let y_len = width * height;
    let uv_len = width * height / 2;
    out.clear();
    out.resize(y_len + uv_len, 0);

    let (y_plane, uv_plane) = out.split_at_mut(y_len);
    let row_bytes = width * 4;

    for (row_pair, (y_rows, uv)) in y_plane
        .chunks_mut(width * 2)
        .zip(uv_plane.chunks_mut(width))
        .enumerate()
    {
        let (y0, y1) = y_rows.split_at_mut(width);
        let row0 = (row_pair * 2) * src_pitch;
        let row1 = row0 + src_pitch;
        let src0 = &bgra[row0..row0 + row_bytes];
        let src1 = &bgra[row1..row1 + row_bytes];

        for x_pair in 0..width / 2 {
            let off0 = x_pair * 8;
            let off1 = off0 + 4;
            // Four pixels of the 2x2 block: p00 p01 p10 p11.
            let (b00, g00, r00) = (
                src0[off0] as i32,
                src0[off0 + 1] as i32,
                src0[off0 + 2] as i32,
            );
            let (b01, g01, r01) = (
                src0[off1] as i32,
                src0[off1 + 1] as i32,
                src0[off1 + 2] as i32,
            );
            let (b10, g10, r10) = (
                src1[off0] as i32,
                src1[off0 + 1] as i32,
                src1[off0 + 2] as i32,
            );
            let (b11, g11, r11) = (
                src1[off1] as i32,
                src1[off1 + 1] as i32,
                src1[off1 + 2] as i32,
            );

            let x = x_pair * 2;
            y0[x] = luma(r00, g00, b00);
            y0[x + 1] = luma(r01, g01, b01);
            y1[x] = luma(r10, g10, b10);
            y1[x + 1] = luma(r11, g11, b11);

            let r = r00 + r01 + r10 + r11;
            let g = g00 + g01 + g10 + g11;
            let b = b00 + b01 + b10 + b11;
            let u = ((-26 * r - 87 * g + 112 * b + 512) >> 10) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 512) >> 10) + 128;
            uv[x] = u.clamp(0, 255) as u8;
            uv[x + 1] = v.clamp(0, 255) as u8;
        }
    }

    y_len + uv_len
}

/// Converts BGRA into tightly packed NV12 at an arbitrary even output size.
/// When the sizes match this is exactly [`bgra_to_nv12`]; otherwise a
/// bilinear resample is used so downscaled remote desktops keep text readable
/// without the shimmering of nearest-neighbour sampling.
pub fn bgra_to_nv12_scaled(
    bgra: &[u8],
    src_pitch: usize,
    src_width: usize,
    src_height: usize,
    dst_width: usize,
    dst_height: usize,
    out: &mut Vec<u8>,
) -> usize {
    let sw = src_width & !1;
    let sh = src_height & !1;
    let dw = dst_width & !1;
    let dh = dst_height & !1;
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        out.clear();
        return 0;
    }
    if sw == dw && sh == dh {
        return bgra_to_nv12(bgra, src_pitch, sw, sh, out);
    }

    let xmap: Vec<(usize, usize, i32)> = (0..dw).map(|x| axis_sample(x, dw, sw)).collect();
    let ymap: Vec<(usize, usize, i32)> = (0..dh).map(|y| axis_sample(y, dh, sh)).collect();

    let y_len = dw * dh;
    let uv_len = y_len / 2;
    out.clear();
    out.resize(y_len + uv_len, 0);
    let (y_plane, uv_plane) = out.split_at_mut(y_len);
    let src_row_bytes = sw * 4;

    for out_pair_y in 0..dh / 2 {
        let oy0 = out_pair_y * 2;
        let oy1 = oy0 + 1;
        let (y0a, y1a, wya) = ymap[oy0];
        let (y0b, y1b, wyb) = ymap[oy1];
        let row_y0a = &bgra[y0a * src_pitch..y0a * src_pitch + src_row_bytes];
        let row_y1a = &bgra[y1a * src_pitch..y1a * src_pitch + src_row_bytes];
        let row_y0b = &bgra[y0b * src_pitch..y0b * src_pitch + src_row_bytes];
        let row_y1b = &bgra[y1b * src_pitch..y1b * src_pitch + src_row_bytes];
        let (head, rest) = y_plane.split_at_mut(oy1 * dw);
        let (tail, _) = rest.split_at_mut(dw);
        let out_y0 = &mut head[oy0 * dw..(oy0 + 1) * dw];
        let out_y1 = &mut tail[..dw];
        let uv_row = &mut uv_plane[out_pair_y * dw..(out_pair_y + 1) * dw];

        for x_pair in 0..dw / 2 {
            let ox0 = x_pair * 2;
            let ox1 = ox0 + 1;
            let (x0a, x1a, wxa) = xmap[ox0];
            let (x0b, x1b, wxb) = xmap[ox1];

            let (r00, g00, b00) = sample_bilinear(row_y0a, row_y1a, x0a, x1a, wxa, wya);
            let (r01, g01, b01) = sample_bilinear(row_y0a, row_y1a, x0b, x1b, wxb, wya);
            let (r10, g10, b10) = sample_bilinear(row_y0b, row_y1b, x0a, x1a, wxa, wyb);
            let (r11, g11, b11) = sample_bilinear(row_y0b, row_y1b, x0b, x1b, wxb, wyb);

            out_y0[ox0] = luma(r00, g00, b00);
            out_y0[ox1] = luma(r01, g01, b01);
            out_y1[ox0] = luma(r10, g10, b10);
            out_y1[ox1] = luma(r11, g11, b11);

            let r = r00 + r01 + r10 + r11;
            let g = g00 + g01 + g10 + g11;
            let b = b00 + b01 + b10 + b11;
            let u = ((-26 * r - 87 * g + 112 * b + 512) >> 10) + 128;
            let v = ((112 * r - 102 * g - 10 * b + 512) >> 10) + 128;
            uv_row[ox0] = u.clamp(0, 255) as u8;
            uv_row[ox1] = v.clamp(0, 255) as u8;
        }
    }

    y_len + uv_len
}

/// Maps one output pixel centre to source pixel indices and a 1/256 bilinear
/// weight. Uses integer arithmetic only; result is `(x0, x1, weight_of_x1)`.
fn axis_sample(dst_index: usize, dst_len: usize, src_len: usize) -> (usize, usize, i32) {
    if dst_len <= 1 || src_len <= 1 {
        return (0, 0, 0);
    }
    let num = (2 * dst_index as i64 + 1) * src_len as i64 - dst_len as i64;
    let den = 2 * dst_len as i64;
    let max_num = (src_len as i64 - 1) * den;
    if num <= 0 {
        (0, 0, 0)
    } else if num >= max_num {
        (src_len - 1, src_len - 1, 0)
    } else {
        let x0 = (num / den) as usize;
        let remainder = num - x0 as i64 * den;
        let weight = (remainder * 256 + den / 2) / den;
        (x0, x0 + 1, weight.clamp(0, 256) as i32)
    }
}

#[inline(always)]
fn sample_bilinear(
    row0: &[u8],
    row1: &[u8],
    x0: usize,
    x1: usize,
    wx: i32,
    wy: i32,
) -> (i32, i32, i32) {
    let i0 = x0 * 4;
    let i1 = x1 * 4;
    let top_r = row0[i0 + 2] as i32 * (256 - wx) + row0[i1 + 2] as i32 * wx;
    let top_g = row0[i0 + 1] as i32 * (256 - wx) + row0[i1 + 1] as i32 * wx;
    let top_b = row0[i0] as i32 * (256 - wx) + row0[i1] as i32 * wx;
    let bot_r = row1[i0 + 2] as i32 * (256 - wx) + row1[i1 + 2] as i32 * wx;
    let bot_g = row1[i0 + 1] as i32 * (256 - wx) + row1[i1 + 1] as i32 * wx;
    let bot_b = row1[i0] as i32 * (256 - wx) + row1[i1] as i32 * wx;
    let r = (top_r * (256 - wy) + bot_r * wy + 32768) >> 16;
    let g = (top_g * (256 - wy) + bot_g * wy + 32768) >> 16;
    let b = (top_b * (256 - wy) + bot_b * wy + 32768) >> 16;
    (r, g, b)
}

#[inline(always)]
fn luma(r: i32, g: i32, b: i32) -> u8 {
    // BT.709 limited range: Y = 16..235.
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16).clamp(0, 255) as u8
}

/// Converts a tight BGRA buffer (pitch = width * 4) to NV12.
pub fn bgra_to_nv12_tight(bgra: &[u8], width: usize, height: usize, out: &mut Vec<u8>) -> usize {
    bgra_to_nv12(bgra, width * 4, width, height, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(color: [u8; 4], width: usize, height: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(width * height * 4);
        for _ in 0..width * height {
            data.extend_from_slice(&color);
        }
        data
    }

    #[test]
    fn white_and_black_have_neutral_chroma_and_limited_luma() {
        let mut out = Vec::new();
        let white = fill([255, 255, 255, 255], 8, 4);
        let written = bgra_to_nv12_tight(&white, 8, 4, &mut out);
        assert_eq!(written, out.len());
        assert_eq!(out.len(), 8 * 4 * 3 / 2);
        assert!((out[0] as i32 - 235).abs() <= 2, "white luma {}", out[0]);
        for uv in &out[8 * 4..] {
            assert!((*uv as i32 - 128).abs() <= 1, "white chroma {uv}");
        }

        let black = fill([0, 0, 0, 255], 8, 4); // BGRA black (alpha 255)
        bgra_to_nv12_tight(&black, 8, 4, &mut out);
        assert!(out[0] <= 18, "black luma {}", out[0]);
        for uv in &out[8 * 4..] {
            assert!((*uv as i32 - 128).abs() <= 1);
        }
    }

    #[test]
    fn red_has_expected_chroma_signs() {
        let red = fill([0, 0, 255, 255], 4, 2);
        let mut out = Vec::new();
        bgra_to_nv12_tight(&red, 4, 2, &mut out);
        let u = out[8] as i32;
        let v = out[9] as i32;
        assert!(u < 110, "U should be below neutral for red, got {u}");
        assert!(v > 200, "V should be high for red, got {v}");
    }

    #[test]
    fn scaled_native_size_matches_direct_conversion() {
        let width = 8;
        let height = 4;
        let mut source = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let off = (y * width + x) * 4;
                source[off] = (x * 31) as u8;
                source[off + 1] = (y * 67) as u8;
                source[off + 2] = ((x + y) * 29) as u8;
                source[off + 3] = 255;
            }
        }
        let mut direct = Vec::new();
        let mut scaled = Vec::new();
        bgra_to_nv12_tight(&source, width, height, &mut direct);
        let written = bgra_to_nv12_scaled(
            &source,
            width * 4,
            width,
            height,
            width,
            height,
            &mut scaled,
        );
        assert_eq!(written, direct.len());
        assert_eq!(scaled, direct);
    }

    #[test]
    fn scaled_uniform_colors_keep_luma_and_chroma() {
        let mut out = Vec::new();
        let white = fill([255, 255, 255, 255], 16, 8);
        let written = bgra_to_nv12_scaled(&white, 16 * 4, 16, 8, 8, 4, &mut out);
        assert_eq!(written, 8 * 4 * 3 / 2);
        assert_eq!(out.len(), written);
        assert!((out[0] as i32 - 235).abs() <= 2, "white luma {}", out[0]);
        for uv in &out[8 * 4..] {
            assert!((*uv as i32 - 128).abs() <= 1, "white chroma {uv}");
        }

        let red = fill([0, 0, 255, 255], 16, 8);
        bgra_to_nv12_scaled(&red, 16 * 4, 16, 8, 4, 6, &mut out);
        assert_eq!(out.len(), 4 * 6 * 3 / 2);
        let (u, v) = (out[4 * 6] as i32, out[4 * 6 + 1] as i32);
        assert!(u < 110, "U should be below neutral for red, got {u}");
        assert!(v > 200, "V should be high for red, got {v}");
    }

    #[test]
    fn scaled_conversion_preserves_left_right_colors_and_pitch() {
        let width = 16;
        let height = 8;
        let pitch = 16 * 4 + 12;
        let mut source = vec![0u8; pitch * height];
        for y in 0..height {
            for x in 0..width {
                let off = y * pitch + x * 4;
                if x < width / 2 {
                    source[off] = 0;
                    source[off + 1] = 0;
                    source[off + 2] = 255;
                } else {
                    source[off] = 255;
                    source[off + 1] = 0;
                    source[off + 2] = 0;
                }
            }
        }
        let mut out = Vec::new();
        bgra_to_nv12_scaled(&source, pitch, width, height, 8, 4, &mut out);
        let uv = &out[8 * 4..];
        let red_u = uv[0] as i32;
        let red_v = uv[1] as i32;
        let blue_u = uv[6] as i32;
        let blue_v = uv[7] as i32;
        assert!(
            red_u < 110 && red_v > 200,
            "left half must be red: {red_u},{red_v}"
        );
        assert!(
            blue_u > 200 && blue_v < 140,
            "right half must be blue: {blue_u},{blue_v}"
        );
    }

    #[test]
    fn scaled_conversion_handles_odd_dimensions_without_panicking() {
        let source = fill([10, 200, 80, 255], 7, 5);
        let mut out = Vec::new();
        let written = bgra_to_nv12_scaled(&source, 7 * 4, 7, 5, 5, 3, &mut out);
        assert_eq!(written, 4 * 2 * 3 / 2);
        assert_eq!(out.len(), written);
    }

    #[test]
    fn respects_source_pitch_and_odd_dimensions() {
        let width = 4;
        let height = 4;
        let pitch = 24; // padded row
        let mut data = vec![0u8; pitch * height];
        for y in 0..height {
            for x in 0..width {
                let off = y * pitch + x * 4;
                data[off] = 0;
                data[off + 1] = 0;
                data[off + 2] = 255;
            }
        }
        let mut out = Vec::new();
        // Odd width is rounded down, no panic and only even columns converted.
        let written = bgra_to_nv12(&data, pitch, 5, 3, &mut out);
        assert_eq!(written, 4 * 2 * 3 / 2);
        assert!(out[0] > 40 && out[0] < 100);
    }
}

#[test]
#[ignore = "run on the target CPU with --release --ignored --nocapture"]
fn profile_1080p_conversion() {
    let source = vec![127u8; 1920 * 1080 * 4];
    let mut dst = Vec::new();
    let mut times = Vec::new();
    for _ in 0..90 {
        let start = std::time::Instant::now();
        bgra_to_nv12_tight(std::hint::black_box(&source), 1920, 1080, &mut dst);
        std::hint::black_box(&dst);
        times.push(start.elapsed());
    }
    times.sort();
    eprintln!("1080p NV12 p50={:?} p95={:?}", times[45], times[85]);
}
