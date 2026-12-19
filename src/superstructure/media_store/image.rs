use super::compression::saved_ratio;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("decode failed: {0}")]
    Decode(String),
    #[error("encode failed: {0}")]
    Encode(String),
}

pub fn decode(bytes: &[u8]) -> Result<DynamicImage, ImageError> {
    image::load_from_memory(bytes).map_err(|e| ImageError::Decode(e.to_string()))
}

pub fn scale_to_fit(
    img: &DynamicImage,
    max_width: u32,
    max_height: u32,
    fast: bool,
) -> DynamicImage {
    if max_width == 0 && max_height == 0 {
        return img.clone();
    }
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img.clone();
    }

    let target_w = if max_width == 0 {
        (max_height as f64 * w as f64 / h as f64).round() as u32
    } else {
        max_width
    };
    let target_h = if max_height == 0 {
        (max_width as f64 * h as f64 / w as f64).round() as u32
    } else {
        max_height
    };

    if target_w >= w && target_h >= h {
        return img.clone();
    }

    if fast {
        img.resize(target_w, target_h, FilterType::Nearest)
    } else {
        img.thumbnail(target_w, target_h)
    }
}

pub fn encode_png(img: &DynamicImage) -> Result<Vec<u8>, ImageError> {
    let mut buf = Vec::new();
    let encoder = PngEncoder::new(&mut buf);
    img.write_with_encoder(encoder)
        .map_err(|e| ImageError::Encode(e.to_string()))?;
    Ok(buf)
}

pub fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, ImageError> {
    let mut buf = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    img.write_with_encoder(encoder)
        .map_err(|e| ImageError::Encode(e.to_string()))?;
    Ok(buf)
}

pub fn reencode_for_storage(
    bytes: &[u8],
    lossy_threshold_bytes: usize,
    min_saved_ratio: f64,
) -> Result<Option<(Vec<u8>, bool)>, ImageError> {
    let img = decode(bytes)?;
    let (encoded, lossy) = if bytes.len() > lossy_threshold_bytes {
        (encode_jpeg(&img, 82)?, true)
    } else {
        (encode_png(&img)?, false)
    };

    if saved_ratio(bytes.len(), encoded.len()) < min_saved_ratio {
        return Ok(None);
    }
    Ok(Some((encoded, lossy)))
}

pub fn scale_bytes(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
    fast: bool,
    jpeg_quality: u8,
) -> Result<Vec<u8>, ImageError> {
    let img = decode(bytes)?;
    let scaled = scale_to_fit(&img, max_width, max_height, fast);
    if scaled.color().has_alpha() {
        encode_png(&scaled)
    } else {
        encode_jpeg(&scaled, jpeg_quality)
    }
}