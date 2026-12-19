use super::config::CompressionLevel;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use std::io::{Read, Write};

pub fn compress_bytes(data: &[u8], level: CompressionLevel) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(data.len() / 2), level.as_flate2());
    encoder.write_all(data)?;
    encoder.finish()
}

pub fn decompress_bytes(data: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut decoder = GzDecoder::new(data);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out)?;
    Ok(out)
}

pub fn looks_like_gzip(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0x1f && data[1] == 0x8b
}

pub fn saved_ratio(original_len: usize, processed_len: usize) -> f64 {
    if original_len == 0 {
        return 0.0;
    }
    1.0 - (processed_len as f64 / original_len as f64)
}