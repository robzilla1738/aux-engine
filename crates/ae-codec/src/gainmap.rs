//! HDR gain-map extraction and application (Ultra HDR / ISO 21496-1).
//!
//! Spec: Adobe/Google Ultra HDR Image Format (`hdrgm` XMP namespace + MPF APP2);
//! ISO/TS 21496-1 (gain-map metadata and SDR-to-HDR rendering equation).

use crate::error::CodecError;
use crate::image::{Container, sniff};
use crate::jpeg::{JPEG_PREFIX, decode_jpeg};
use crate::png::Image;

/// Per-channel ISO 21496-1 / Ultra HDR gain-map tone-mapping parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct GainMapMetadata {
    /// Log2 minimum boost per channel (`hdrgm:GainMapMin`).
    pub gain_map_min: [f32; 3],
    /// Log2 maximum boost per channel (`hdrgm:GainMapMax`).
    pub gain_map_max: [f32; 3],
    /// Gain-map decoding gamma per channel (`hdrgm:Gamma`).
    pub gamma: [f32; 3],
    /// SDR luminance offset per channel (`hdrgm:OffsetSDR`).
    pub offset_sdr: [f32; 3],
    /// HDR luminance offset per channel (`hdrgm:OffsetHDR`).
    pub offset_hdr: [f32; 3],
    /// Minimum log2 display headroom where gain map applies (`hdrgm:HDRCapacityMin`).
    pub hdr_capacity_min: f32,
    /// Maximum log2 display headroom for full gain map (`hdrgm:HDRCapacityMax`).
    pub hdr_capacity_max: f32,
    /// Whether the base image is HDR rather than SDR (`hdrgm:BaseRenditionIsHDR`).
    pub base_rendition_is_hdr: bool,
}

impl Default for GainMapMetadata {
    fn default() -> Self {
        Self {
            gain_map_min: [0.0; 3],
            gain_map_max: [1.0; 3],
            gamma: [1.0; 3],
            offset_sdr: [1.0 / 64.0; 3],
            offset_hdr: [1.0 / 64.0; 3],
            hdr_capacity_min: 0.0,
            hdr_capacity_max: 1.0,
            base_rendition_is_hdr: false,
        }
    }
}

/// Decoded gain-map image paired with its tone-mapping metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedGainMap {
    /// Metadata controlling how the gain map modulates the base rendition.
    pub metadata: GainMapMetadata,
    /// Decoded gain-map pixels (grayscale replicated into RGB, or RGB).
    pub map: Image,
}

/// Extracts an embedded HDR gain map from a supported container (Ultra HDR
/// JPEG MPF + XMP `hdrgm:*`), returning `Ok(None)` when absent.
///
/// # Errors
/// Returns [`CodecError`] when a gain map is present but its JPEG stream or
/// metadata is malformed or exceeds [`crate::MAX_IMAGE_BYTES`].
pub fn extract_gain_map(bytes: &[u8]) -> Result<Option<DecodedGainMap>, CodecError> {
    match sniff(bytes) {
        Some(Container::Jpeg) => extract_jpeg_gain_map(bytes),
        Some(Container::Avif) => crate::avif::extract_avif_gain_map(bytes),
        Some(_) => Ok(None),
        None => Err(CodecError::UnknownFormat),
    }
}

/// Applies a decoded gain map to `base` at target log2 `display_headroom`
/// (where `0.0` is SDR and positive values scale toward HDR).
///
/// Spec: ISO/TS 21496-1 §6.4 (applying a gain map using clamped weight `w`).
///
/// # Errors
/// Returns [`CodecError::Invalid`] if `display_headroom` is non-finite or
/// negative, or [`CodecError::OversizedImage`] if allocation fails.
pub fn apply_gain_map(
    base: &Image,
    gain_map: &DecodedGainMap,
    display_headroom: f32,
) -> Result<Image, CodecError> {
    if !display_headroom.is_finite() || display_headroom < 0.0 {
        return Err(CodecError::Invalid("hdr headroom"));
    }
    let meta = &gain_map.metadata;
    let denom = meta.hdr_capacity_max - meta.hdr_capacity_min;
    if denom <= 0.0 {
        return Ok(base.clone());
    }
    let mut weight = ((display_headroom - meta.hdr_capacity_min) / denom).clamp(0.0, 1.0);
    if meta.base_rendition_is_hdr {
        weight = 1.0 - weight;
    }
    if weight == 0.0 {
        return Ok(base.clone());
    }
    let rgba_len = Image::checked_rgba_len(base.width(), base.height())?;
    let mut out = Vec::new();
    out.try_reserve_exact(rgba_len)
        .map_err(|_| CodecError::OversizedImage)?;
    let bw = usize::try_from(base.width()).map_err(|_| CodecError::OversizedImage)?;
    let bh = usize::try_from(base.height()).map_err(|_| CodecError::OversizedImage)?;
    let gw = usize::try_from(gain_map.map.width()).map_err(|_| CodecError::OversizedImage)?;
    let gh = usize::try_from(gain_map.map.height()).map_err(|_| CodecError::OversizedImage)?;
    let base_px = base.rgba();
    let gm_px = gain_map.map.rgba();

    for y in 0..bh {
        let gy = (y * gh) / bh;
        for x in 0..bw {
            let gx = (x * gw) / bw;
            let b_off = (y * bw + x) * 4;
            let g_off = (gy * gw + gx) * 4;
            for ch in 0..3 {
                let sdr = srgb_to_linear(f32::from(base_px[b_off + ch]) / 255.0);
                let encoded = f32::from(gm_px[g_off + ch]) / 255.0;
                let gamma = meta.gamma[ch].max(1e-6);
                let log_gain = encoded.powf(1.0 / gamma)
                    * (meta.gain_map_max[ch] - meta.gain_map_min[ch])
                    + meta.gain_map_min[ch];
                let gain = (log_gain * weight).exp2();
                let mapped = (sdr + meta.offset_sdr[ch]) * gain - meta.offset_hdr[ch];
                out.push(linear_to_srgb_u8(mapped.max(0.0)));
            }
            out.push(base_px[b_off + 3]);
        }
    }
    Image::from_rgba(base.width(), base.height(), out)
}

fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    let encoded = if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = (encoded.clamp(0.0, 1.0) * 255.0).round() as u8;
    byte
}

fn extract_jpeg_gain_map(input: &[u8]) -> Result<Option<DecodedGainMap>, CodecError> {
    if !input.starts_with(&JPEG_PREFIX) {
        return Err(CodecError::UnknownFormat);
    }
    let mut pos = 2_usize;
    let mut xmp_meta: Option<GainMapMetadata> = None;
    let mut mpf_secondary: Option<(usize, usize)> = None;
    while pos < input.len() {
        if input.get(pos) != Some(&0xFF) {
            break;
        }
        while input.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let Some(&marker) = input.get(pos) else {
            break;
        };
        pos += 1;
        match marker {
            0x01 | 0xD0..=0xD7 | 0xD8 => {}
            0xD9 | 0xDA | 0x00 => break,
            _ => {
                let Some(len_bytes) = input.get(pos..pos.saturating_add(2)) else {
                    break;
                };
                let seg_len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
                if seg_len < 2 {
                    break;
                }
                let start = pos + 2;
                let end = pos.saturating_add(seg_len);
                let Some(payload) = input.get(start..end) else {
                    break;
                };
                if marker == 0xE1
                    && let Some(xmp) = payload.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0")
                    && let Ok(text) = std::str::from_utf8(xmp)
                    && let Some(parsed) = parse_hdrgm_xmp(text)
                {
                    xmp_meta = Some(parsed);
                } else if marker == 0xE2
                    && let Some(mpf) = payload.strip_prefix(b"MPF\0")
                    && let Some(offset_and_size) = parse_mpf_secondary_offset(mpf, start + 4)
                {
                    mpf_secondary = Some(offset_and_size);
                }
                pos = end;
            }
        }
    }
    let Some(metadata) = xmp_meta else {
        return Ok(None);
    };
    let Some((offset, size)) = mpf_secondary else {
        return Ok(None);
    };
    let end = offset
        .checked_add(size)
        .ok_or(CodecError::Malformed("mpf gain map"))?;
    let gain_bytes = input
        .get(offset..end)
        .ok_or(CodecError::Malformed("mpf gain map"))?;
    let map = decode_jpeg(gain_bytes)?;
    Ok(Some(DecodedGainMap { metadata, map }))
}

/// Parses CIPA DC-007 MPF APP2 TIFF IFD0 to locate the secondary JPEG stream.
fn parse_mpf_secondary_offset(mpf: &[u8], mpf_base: usize) -> Option<(usize, usize)> {
    let little = match mpf.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let r16 = |off: usize| -> Option<u16> {
        let b: [u8; 2] = mpf.get(off..off.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let r32 = |off: usize| -> Option<u32> {
        let b: [u8; 4] = mpf.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    if r16(2)? != 42 {
        return None;
    }
    let ifd = usize::try_from(r32(4)?).ok()?;
    let count = usize::from(r16(ifd)?);
    let mut mp_entry_off = None;
    let mut num_images = 0_usize;
    for i in 0..count {
        let entry = ifd.checked_add(2 + i * 12)?;
        let tag = r16(entry)?;
        if tag == 0xB001 {
            num_images = usize::try_from(r32(entry + 8)?).ok()?;
        } else if tag == 0xB002 {
            mp_entry_off = Some(usize::try_from(r32(entry + 8)?).ok()?);
        }
    }
    if num_images < 2 {
        return None;
    }
    let second = mp_entry_off?.checked_add(16)?;
    let size = usize::try_from(r32(second + 4)?).ok()?;
    let rel_offset = usize::try_from(r32(second + 8)?).ok()?;
    if size == 0 || rel_offset == 0 {
        return None;
    }
    let abs_offset = mpf_base.checked_add(rel_offset)?;
    Some((abs_offset, size))
}

/// Parses `hdrgm:*` attributes from an Adobe XMP packet.
fn parse_hdrgm_xmp(xmp: &str) -> Option<GainMapMetadata> {
    if !xmp.contains("hdrgm:") {
        return None;
    }
    let mut meta = GainMapMetadata::default();
    let mut saw_any = false;
    if let Some(v) = xmp_attr_scalar(xmp, "hdrgm:GainMapMin") {
        meta.gain_map_min = [v; 3];
        saw_any = true;
    }
    if let Some(v) = xmp_attr_scalar(xmp, "hdrgm:GainMapMax") {
        meta.gain_map_max = [v; 3];
        saw_any = true;
    }
    if let Some(v) = xmp_attr_scalar(xmp, "hdrgm:Gamma") {
        meta.gamma = [v; 3];
        saw_any = true;
    }
    if let Some(v) = xmp_attr_scalar(xmp, "hdrgm:OffsetSDR") {
        meta.offset_sdr = [v; 3];
        saw_any = true;
    }
    if let Some(v) = xmp_attr_scalar(xmp, "hdrgm:OffsetHDR") {
        meta.offset_hdr = [v; 3];
        saw_any = true;
    }
    if let Some(v) = xmp_attr_scalar(xmp, "hdrgm:HDRCapacityMin") {
        meta.hdr_capacity_min = v;
        saw_any = true;
    }
    if let Some(v) = xmp_attr_scalar(xmp, "hdrgm:HDRCapacityMax") {
        meta.hdr_capacity_max = v;
        saw_any = true;
    }
    if let Some(raw) = xmp_attr_str(xmp, "hdrgm:BaseRenditionIsHDR") {
        meta.base_rendition_is_hdr = raw.eq_ignore_ascii_case("True");
        saw_any = true;
    }
    saw_any.then_some(meta)
}

fn xmp_attr_str<'a>(xmp: &'a str, key: &str) -> Option<&'a str> {
    let idx = xmp.find(key)?;
    let rest = xmp.get(idx + key.len()..)?.trim_start().strip_prefix('=')?;
    let rest = rest.trim_start();
    let quote = rest.as_bytes().first().copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let body = rest.get(1..)?;
    body.split_once(char::from(quote))
        .map(|(val, _)| val.trim())
}

fn xmp_attr_scalar(xmp: &str, key: &str) -> Option<f32> {
    let raw = xmp_attr_str(xmp, key)?;
    let value = raw.parse::<f32>().ok()?;
    value.is_finite().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hdrgm_xmp_and_applies_gain_map() -> Result<(), CodecError> {
        let xmp = r#"<x:xmpmeta><rdf:RDF><rdf:Description hdrgm:GainMapMin="0" hdrgm:GainMapMax="2" hdrgm:Gamma="1" hdrgm:HDRCapacityMin="0" hdrgm:HDRCapacityMax="2" hdrgm:BaseRenditionIsHDR="False"/></rdf:RDF></x:xmpmeta>"#;
        let meta = parse_hdrgm_xmp(xmp).ok_or(CodecError::Invalid("missing xmp"))?;
        assert!((meta.gain_map_max[0] - 2.0).abs() < 1e-6);

        let base = Image::from_rgba(1, 1, vec![128, 128, 128, 255])?;
        let map = Image::from_rgba(1, 1, vec![255, 255, 255, 255])?;
        let gm = DecodedGainMap {
            metadata: meta,
            map,
        };
        let sdr = apply_gain_map(&base, &gm, 0.0)?;
        assert_eq!(sdr.rgba(), base.rgba());
        let hdr = apply_gain_map(&base, &gm, 1.0)?;
        assert!(
            hdr.rgba()[0] > base.rgba()[0],
            "expected boosted pixel, got {:?}",
            hdr.rgba()
        );
        assert_eq!(hdr.rgba()[3], 255);
        Ok(())
    }

    #[test]
    fn returns_none_for_standard_jpeg_without_gain_map() -> Result<(), CodecError> {
        let jpeg = include_bytes!("../tests/fixtures/baseline.jpg");
        assert_eq!(extract_gain_map(jpeg)?, None);
        Ok(())
    }
}
