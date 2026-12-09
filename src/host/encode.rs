//! JPEG frames. Every frame is a keyframe so a later codec can reuse
//! [`crate::proto::VideoFrame`] without a new message type.

use crate::proto::MAX_LONG_SIDE;
use anyhow::{bail, Context, Result};

pub fn fit_size(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let max_w = max_w.clamp(1, MAX_LONG_SIDE);
    let max_h = max_h.clamp(1, MAX_LONG_SIDE);
    let src_w = src_w.max(1);
    let src_h = src_h.max(1);
    if src_w <= max_w && src_h <= max_h {
        return (src_w, src_h);
    }
    let scale = (max_w as f64 / src_w as f64).min(max_h as f64 / src_h as f64);
    let w = ((src_w as f64 * scale).round() as u32).clamp(1, max_w);
    let h = ((src_h as f64 * scale).round() as u32).clamp(1, max_h);
    (w, h)
}

/// Exact encode size for matching a client window. Never exceeds the long-side cap.
pub fn match_size(width: u32, height: u32) -> (u32, u32) {
    (
        width.clamp(16, MAX_LONG_SIDE),
        height.clamp(16, MAX_LONG_SIDE),
    )
}

/// Desktop region shown when cover-scaling `sw`x`sh` into `dw`x`dh`.
/// Returns `(src_x, src_y, src_w, src_h)` in source pixels.
pub fn cover_source_rect(sw: u32, sh: u32, dw: u32, dh: u32) -> (u32, u32, u32, u32) {
    let sw = sw.max(1) as f64;
    let sh = sh.max(1) as f64;
    let dw = dw.max(1) as f64;
    let dh = dh.max(1) as f64;
    let scale = (dw / sw).max(dh / sh);
    let src_w = (dw / scale).clamp(1.0, sw);
    let src_h = (dh / scale).clamp(1.0, sh);
    let src_x = ((sw - src_w) * 0.5).round().clamp(0.0, sw - src_w);
    let src_y = ((sh - src_h) * 0.5).round().clamp(0.0, sh - src_h);
    (
        src_x as u32,
        src_y as u32,
        src_w.round().max(1.0) as u32,
        src_h.round().max(1.0) as u32,
    )
}

pub fn scale_bgra(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Result<Vec<u8>> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        bail!("empty image");
    }
    let need = sw as usize * sh as usize * 4;
    if src.len() < need {
        bail!("pixel buffer is shorter than {sw}x{sh}");
    }
    if sw == dw && sh == dh {
        return Ok(src[..need].to_vec());
    }
    if sw.is_multiple_of(dw) && sh.is_multiple_of(dh) {
        let fx = sw / dw;
        let fy = sh / dh;
        if (1..=8).contains(&fx) && (1..=8).contains(&fy) {
            return Ok(box_downscale(src, sw, sh, dw, dh, fx, fy));
        }
    }
    Ok(nearest(src, sw, sh, dw, dh))
}

/// Scale the source so it covers `dw`x`dh`, center-cropped. The output is exactly
/// `dw`x`dh`, which lets the viewer fill the client window with no letterboxing.
pub fn scale_bgra_cover(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Result<Vec<u8>> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        bail!("empty image");
    }
    let need = sw as usize * sh as usize * 4;
    if src.len() < need {
        bail!("pixel buffer is shorter than {sw}x{sh}");
    }
    if sw == dw && sh == dh {
        return Ok(src[..need].to_vec());
    }
    let (sx0, sy0, src_w, src_h) = cover_source_rect(sw, sh, dw, dh);
    let mut dst = vec![0u8; dw as usize * dh as usize * 4];
    for y in 0..dh {
        let sy = sy0 + (y as u64 * src_h as u64 / dh as u64) as u32;
        for x in 0..dw {
            let sx = sx0 + (x as u64 * src_w as u64 / dw as u64) as u32;
            let si = ((sy.min(sh - 1) * sw + sx.min(sw - 1)) * 4) as usize;
            let di = ((y * dw + x) * 4) as usize;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    Ok(dst)
}

fn box_downscale(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, fx: u32, fy: u32) -> Vec<u8> {
    let mut dst = vec![0u8; dw as usize * dh as usize * 4];
    let area = (fx * fy) as u32;
    for y in 0..dh {
        for x in 0..dw {
            let mut sum = [0u32; 4];
            let y0 = y * fy;
            let x0 = x * fx;
            for oy in 0..fy {
                let row = (y0 + oy) * sw;
                for ox in 0..fx {
                    let si = ((row + x0 + ox) * 4) as usize;
                    for channel in 0..4 {
                        sum[channel] += src[si + channel] as u32;
                    }
                }
            }
            let di = ((y * dw + x) * 4) as usize;
            for channel in 0..4 {
                dst[di + channel] = (sum[channel] / area) as u8;
            }
        }
    }
    let _ = sh;
    dst
}

fn nearest(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut dst = vec![0u8; dw as usize * dh as usize * 4];
    for y in 0..dh {
        let sy = (y as u64 * sh as u64 / dh as u64) as u32;
        for x in 0..dw {
            let sx = (x as u64 * sw as u64 / dw as u64) as u32;
            let si = ((sy * sw + sx) * 4) as usize;
            let di = ((y * dw + x) * 4) as usize;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    dst
}

pub fn encode_jpeg(bgra: &[u8], width: u32, height: u32, quality: u8, chroma_444: bool) -> Result<Vec<u8>> {
    if width == 0 || height == 0 || width > u16::MAX as u32 || height > u16::MAX as u32 {
        bail!("jpeg size {width}x{height} is outside the encoder range");
    }
    let need = width as usize * height as usize * 4;
    if bgra.len() < need {
        bail!("jpeg source is shorter than {width}x{height}");
    }
    let quality = quality.clamp(1, 100);
    let mut encoded = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut encoded, quality);
    // 4:4:4 keeps text and UI edges sharp. 4:2:0 is smaller and is what the
    // encoder would pick on its own below quality 90.
    let sampling = if chroma_444 {
        jpeg_encoder::SamplingFactor::F_1_1
    } else {
        jpeg_encoder::SamplingFactor::F_2_2
    };
    encoder.set_sampling_factor(sampling);
    encoder
        .encode(
            &bgra[..need],
            width as u16,
            height as u16,
            jpeg_encoder::ColorType::Bgra,
        )
        .context("jpeg encode")?;
    Ok(encoded)
}

pub fn decode_jpeg(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = jpeg_decoder::Decoder::new(std::io::Cursor::new(bytes));
    let pixels = decoder.decode().context("jpeg decode")?;
    let info = decoder.info().context("jpeg has no image info")?;
    let width = info.width as u32;
    let height = info.height as u32;
    let rgba = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            let mut rgba = Vec::with_capacity(pixels.len() / 3 * 4);
            for chunk in pixels.chunks_exact(3) {
                rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            rgba
        }
        jpeg_decoder::PixelFormat::L8 => pixels.iter().flat_map(|p| [*p, *p, *p, 255]).collect(),
        other => bail!("unsupported jpeg pixel format {other:?}"),
    };
    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_k_fits_inside_the_long_side_cap() {
        assert_eq!(fit_size(3840, 2160, MAX_LONG_SIDE, MAX_LONG_SIDE), (2880, 1620));
        assert_eq!(fit_size(1920, 1080, MAX_LONG_SIDE, MAX_LONG_SIDE), (1920, 1080));
    }

    #[test]
    fn box_scale_averages_a_two_by_two_block() {
        let src = vec![
            0, 0, 0, 255, 0, 0, 0, 255, 200, 0, 0, 255, 0, 0, 0, 255,
        ];
        let dst = scale_bgra(&src, 2, 2, 1, 1).unwrap();
        assert_eq!(dst[0], 50);
        assert_eq!(dst[3], 255);
    }

    #[test]
    fn cover_uses_the_exact_client_size() {
        assert_eq!(match_size(2300, 1400), (2300, 1400));
        let (x, y, w, h) = cover_source_rect(2880, 1206, 2300, 1400);
        assert_eq!(x + w <= 2880, true);
        assert_eq!(y + h <= 1206, true);
        // Wider source into taller dest crops the sides.
        assert!(x > 0);
        assert_eq!(y, 0);
    }

    #[test]
    fn cover_scale_outputs_exact_dimensions() {
        let mut src = vec![0u8; 40 * 20 * 4];
        for pixel in src.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[10, 20, 30, 255]);
        }
        let dst = scale_bgra_cover(&src, 40, 20, 16, 16).unwrap();
        assert_eq!(dst.len(), 16 * 16 * 4);
    }

    #[test]
    fn jpeg_round_trip_keeps_dimensions() {
        let mut bgra = vec![0u8; 16 * 16 * 4];
        for pixel in bgra.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[20, 40, 60, 255]);
        }
        let encoded = encode_jpeg(&bgra, 16, 16, 93, true).unwrap();
        let (w, h, rgba) = decode_jpeg(&encoded).unwrap();
        assert_eq!((w, h), (16, 16));
        assert_eq!(rgba.len(), 16 * 16 * 4);
        assert!((rgba[0] as i16 - 60).abs() < 8, "red {}", rgba[0]);
        assert!((rgba[2] as i16 - 20).abs() < 8, "blue {}", rgba[2]);
    }
}
