use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, ImageDecoder, ImageFormat, Limits,
    codecs::{jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder},
    imageops::FilterType,
};
use sha2::{Digest, Sha256};
use std::io::Cursor;

pub(super) const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENCODED: usize = MAX_BYTES.div_ceil(3) * 4;
pub(super) const MAX_BODY: usize = MAX_ENCODED + 64 * 1024;
const MAX_PIXELS: u64 = 24_000_000;
pub(super) const WEBP: &str = "image/webp";
#[derive(Debug)]
pub(super) enum Invalid {
    Data,
    TooLarge,
}
pub(super) struct Qr {
    pub bytes: Vec<u8>,
    pub revision: String,
}
fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PIXELS as u32);
    limits.max_image_height = Some(MAX_PIXELS as u32);
    limits.max_alloc = Some(196 * 1024 * 1024);
    limits
}
fn decode(mut decoder: impl ImageDecoder) -> Result<DynamicImage, Invalid> {
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(Invalid::Data);
    }
    decoder.set_limits(limits()).map_err(|_| Invalid::Data)?;
    let rotation = decoder.orientation().map_err(|_| Invalid::Data)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| Invalid::Data)?;
    image.apply_orientation(rotation);
    Ok(image)
}
fn normalize(input: Vec<u8>) -> Result<Qr, Invalid> {
    if input.len() > MAX_BYTES {
        return Err(Invalid::TooLarge);
    }
    let format = image::guess_format(&input).map_err(|_| Invalid::Data)?;
    // The portable JPEG decoder is deliberately permissive. Refuse missing
    // end markers before decoding a potentially truncated admin upload.
    if format == ImageFormat::Jpeg && !input.ends_with(&[0xFF, 0xD9]) {
        return Err(Invalid::Data);
    }
    let cursor = Cursor::new(input);
    let mut image = match format {
        ImageFormat::Png => {
            let decoder = PngDecoder::with_limits(cursor, limits()).map_err(|_| Invalid::Data)?;
            if decoder.is_apng().map_err(|_| Invalid::Data)? {
                return Err(Invalid::Data);
            }
            decode(decoder)?
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(cursor).map_err(|_| Invalid::Data)?;
            if decoder.has_animation() {
                return Err(Invalid::Data);
            }
            decode(decoder)?
        }
        ImageFormat::Jpeg => decode(JpegDecoder::new(cursor).map_err(|_| Invalid::Data)?)?,
        _ => return Err(Invalid::Data),
    };
    if image.width() > 1024 || image.height() > 1024 {
        image = image.resize(1024, 1024, FilterType::Lanczos3);
    }
    // A native lossless WebP encoder preserves QR contrast and emits no EXIF
    // or other uploaded metadata. It intentionally produces different bytes
    // from Sharp quality 92, addressed by the hash of these bytes alone.
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, ImageFormat::WebP)
        .map_err(|_| Invalid::Data)?;
    let bytes = output.into_inner();
    if bytes.len() > MAX_BYTES {
        return Err(Invalid::TooLarge);
    }
    let revision = format!("{:x}", Sha256::digest(&bytes));
    Ok(Qr { bytes, revision })
}
pub(super) fn from_base64(value: &str) -> Result<Qr, Invalid> {
    if value.is_empty() {
        return Err(Invalid::Data);
    }
    if value.len() > MAX_ENCODED {
        return Err(Invalid::TooLarge);
    }
    let input = STANDARD.decode(value).map_err(|_| Invalid::Data)?;
    if STANDARD.encode(&input) != value {
        return Err(Invalid::Data);
    }
    normalize(input)
}
#[cfg(any(debug_assertions, test))]
pub(super) fn from_bytes(input: Vec<u8>) -> Result<Qr, Invalid> {
    normalize(input)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn padded_base64_is_required_and_invalid_format_rejected() {
        // Isolate base64 validation from image validation. Use a valid PNG whose
        // encoded bytes actually require padding, then alter only its encoding.
        let mut png = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(1, 1)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let mut png = png.into_inner();
        if png.len() % 3 == 0 {
            // Add a valid tEXt ancillary chunk (keyword "x", empty value, CRC
            // 0x0bc52d72) before IEND. This makes padding independent of how
            // the PNG encoder compresses the image.
            let iend = png.len() - 12;
            assert_eq!(&png[iend..iend + 8], b"\0\0\0\0IEND");
            png.splice(
                iend..iend,
                [
                    0, 0, 0, 2, b't', b'E', b'X', b't', b'x', 0, 11, 197, 45, 114,
                ],
            );
        }
        let encoded = STANDARD.encode(png);
        assert!(encoded.ends_with('='));
        assert!(from_base64(&encoded).is_ok());
        assert!(matches!(
            from_base64(encoded.trim_end_matches('=')),
            Err(Invalid::Data)
        ));
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut noncanonical = encoded.as_bytes().to_vec();
        let last = noncanonical.iter().position(|byte| *byte == b'=').unwrap() - 1;
        let digit = alphabet
            .iter()
            .position(|byte| *byte == noncanonical[last])
            .unwrap();
        // Canonical padding has zero unused low bits; set one without changing the image bytes.
        noncanonical[last] = alphabet[digit | 1];
        assert!(matches!(
            from_base64(std::str::from_utf8(&noncanonical).unwrap()),
            Err(Invalid::Data)
        ));
        assert!(matches!(from_base64("YQ=="), Err(Invalid::Data)));
        assert!(matches!(
            from_base64(&"A".repeat(MAX_ENCODED + 1)),
            Err(Invalid::TooLarge)
        ));
        assert!(matches!(
            from_bytes(vec![0; MAX_BYTES + 1]),
            Err(Invalid::TooLarge)
        ));
        assert_eq!(WEBP, "image/webp");
        assert_eq!(MAX_BODY, 5_657_944);
    }
}
