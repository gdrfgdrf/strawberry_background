use crate::db::models::preclude::CacheRecordsModel;
use crate::domain::models::file_cache_models::{CacheError, WriteCompletion};
use crate::domain::models::storage_models::{EnsureMode, WriteMode};
use bytes::Bytes;
use futures_util::stream::BoxStream;
use std::time::Duration;

pub trait AsyncFileOperator {
    async fn write(
        &self,
        path: String,
        bytes: Bytes,
        write_mode: WriteMode,
        ensure_mode: Option<EnsureMode>,
    ) -> Result<WriteCompletion, CacheError>;

    async fn write_stream(
        &self,
        path: String,
        stream: BoxStream<'static, Result<Bytes, CacheError>>,
    ) -> Result<WriteCompletion, CacheError>;

    async fn read(&self, path: &String) -> Result<Vec<u8>, CacheError>;

    async fn read_stream(
        &self,
        path: &String,
    ) -> Result<BoxStream<'static, Result<Bytes, CacheError>>, CacheError>;

    async fn ensure(
        &self,
        completion: &WriteCompletion,
        timeout: Duration,
    ) -> Result<(), CacheError>;
}

pub trait AsyncFileCacheManager {
    async fn cache(&self, tag: String, sentence: String, bytes: Bytes) -> Result<(), CacheError>;
    async fn should_update(&self, tag: &String, new_sentence: &String) -> Result<bool, CacheError>;
    async fn fetch(&self, tag: &String) -> Result<Vec<u8>, CacheError>;
    async fn ensure_single(&self, tag: &String) -> Result<(), CacheError>;
    async fn persist(&self) -> Result<(), CacheError>;

    async fn record(&self, tag: &String) -> Result<CacheRecordsModel, CacheError>;
    async fn path(&self, tag: &String) -> Result<String, CacheError>;

    async fn store_stream(
        &self,
        tag: String,
        sentence: String,
        stream: BoxStream<'static, Result<Bytes, CacheError>>,
    ) -> Result<(), CacheError>;

    async fn fetch_stream(
        &self,
        tag: &String,
    ) -> Result<BoxStream<'static, Result<Bytes, CacheError>>, CacheError>;

    async fn fetch_scaled(
        &self,
        tag: &String,
        max_width: u32,
        max_height: u32,
    ) -> Result<Vec<u8>, CacheError>;
}
