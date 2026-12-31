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
