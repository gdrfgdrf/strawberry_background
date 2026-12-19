use crate::db::models::preclude::FileType;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionLevel {
    Fast,
    Medium,
    Best,
}

impl CompressionLevel {
    pub fn as_flate2(self) -> flate2::Compression {
        match self {
            CompressionLevel::Fast => flate2::Compression::fast(),
            CompressionLevel::Medium => flate2::Compression::new(6),
            CompressionLevel::Best => flate2::Compression::best(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompressionConfig {
    pub compress_audio: bool,
    pub compress_image: bool,
    pub compress_other: bool,
    pub level: CompressionLevel,
    pub min_bytes: usize,
    pub min_compression_ratio: f64,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            compress_audio: false,
            compress_image: false,
            compress_other: true,
            level: CompressionLevel::Medium,
            min_bytes: 4096,
            min_compression_ratio: 0.10,
        }
    }
}

impl CompressionConfig {
    pub fn should_compress(&self, file_type: FileType, len: usize) -> bool {
        if len < self.min_bytes {
            return false;
        }
        match file_type {
            FileType::Audio => self.compress_audio,
            FileType::Image => self.compress_image,
            FileType::Other => self.compress_other,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageConfig {
    pub lossy_threshold_bytes: usize,
    pub min_saved_ratio: f64,
    pub fast_resize: bool,
    pub jpeg_quality: u8,
}

impl Default for ImageConfig {
    fn default() -> Self {
        Self {
            lossy_threshold_bytes: 256 * 1024,
            min_saved_ratio: 0.10,
            fast_resize: true,
            jpeg_quality: 80,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChannelSpec {
    pub name: String,
    pub extension: Option<String>,
    pub file_type: FileType,
}

#[derive(Debug, Clone)]
pub struct MediaStoreConfig {
    pub base_path: String,
    pub channels: Vec<ChannelSpec>,
    pub write_concurrency: usize,
    pub write_timeout: Duration,
    pub read_timeout: Duration,
    pub compression: CompressionConfig,
    pub image: ImageConfig,
}

impl Default for MediaStoreConfig {
    fn default() -> Self {
        Self {
            base_path: ".".to_string(),
            channels: Vec::new(),
            write_concurrency: 16,
            write_timeout: Duration::from_secs(60),
            read_timeout: Duration::from_secs(60),
            compression: CompressionConfig::default(),
            image: ImageConfig::default(),
        }
    }
}