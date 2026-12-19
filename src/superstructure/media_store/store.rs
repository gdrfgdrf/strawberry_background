use super::compression::{compress_bytes, decompress_bytes, saved_ratio};
use super::config::{CompressionConfig, ImageConfig, MediaStoreConfig};
use super::image::{reencode_for_storage, scale_bytes};
use super::operator::FileOperator;
use crate::db::models::preclude::{
    CacheChannelsActiveModel, CacheChannelsModel, CacheRecordsActiveModel, CacheRecordsModel,
    FileType,
};
use crate::db::services::cache_service::CacheService;
use crate::domain::models::file_cache_models::{CacheError, WriteCompletion};
use crate::domain::models::storage_models::{EnsureMode, WriteMode};
use crate::domain::traits::file_cache_traits::{AsyncFileCacheManager, AsyncFileOperator};
use async_compression::tokio::bufread::GzipDecoder;
use bytes::Bytes;
use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use parking_lot::RwLock;
use sea_orm::ActiveValue;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::runtime::Runtime;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

pub struct MediaStoreCoordinator {
    managers: HashMap<String, Arc<MediaStoreManager>>,
}

impl MediaStoreCoordinator {
    pub async fn new(
        tokio_runtime: Arc<Runtime>,
        config: MediaStoreConfig,
    ) -> Result<Self, CacheError> {
        let channel_names = config
            .channels
            .iter()
            .map(|spec| spec.name.clone())
            .collect::<Vec<String>>();

        let channels = CacheService::find_channels_by_names(channel_names.clone()).await?;
        if channels.is_none() {
            return Err(CacheError::ChannelNotExists(channel_names.join(", ")));
        }
        let mut channels = channels.unwrap();

        let mut pending_channels = Vec::<CacheChannelsActiveModel>::new();
        for (index, channel) in channels.iter_mut().enumerate() {
            if channel.is_some() {
                continue;
            }
            let Some(spec) = config.channels.get(index) else {
                continue;
            };
            pending_channels.push(CacheChannelsActiveModel {
                id: ActiveValue::NotSet,
                name: ActiveValue::Set(spec.name.clone()),
                extension: ActiveValue::Set(spec.extension.clone()),
                file_type: ActiveValue::Set(spec.file_type),
            });
        }

        let names = pending_channels
            .iter()
            .map(|c| c.name.clone().unwrap())
            .collect::<Vec<String>>();
        CacheService::insert_channels(pending_channels).await?;

        let mut pending_channels = VecDeque::from(
            CacheService::find_channels_by_names(names)
                .await?
                .unwrap_or_default()
                .into_iter()
                .map(|c| c.unwrap())
                .collect::<Vec<CacheChannelsModel>>(),
        );

        for channel in channels.iter_mut() {
            if channel.is_some() {
                continue;
            }
            if let Some(pending) = pending_channels.pop_front() {
                *channel = Some(pending);
            }
        }

        let channels = channels
            .into_iter()
            .map(|c| c.unwrap())
            .collect::<Vec<CacheChannelsModel>>();

        let mut managers = HashMap::<String, Arc<MediaStoreManager>>::new();
        for channel in channels {
            let name = channel.name.clone();
            let manager = Arc::new(
                MediaStoreManager::new(
                    tokio_runtime.clone(),
                    config.base_path.clone(),
                    channel,
                    config.compression.clone(),
                    config.image.clone(),
                    config.write_concurrency,
                    config.write_timeout,
                    config.read_timeout,
                )
                    .await?,
            );
            managers.insert(name, manager);
        }

        Ok(Self { managers })
    }

    pub fn manager(&self, channel_name: &String) -> Option<Arc<MediaStoreManager>> {
        self.managers.get(channel_name).cloned()
    }
}

pub struct MediaStoreManager {
    base_path: String,
    channel: CacheChannelsModel,
    records: Arc<RwLock<HashMap<String, CacheRecordsModel>>>,
    operator: Arc<FileOperator>,
    compression: CompressionConfig,
    image: ImageConfig,
    write_timeout: Duration,
}

impl MediaStoreManager {
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        tokio_runtime: Arc<Runtime>,
        base_path: String,
        channel: CacheChannelsModel,
        compression: CompressionConfig,
        image: ImageConfig,
        write_concurrency: usize,
        write_timeout: Duration,
        read_timeout: Duration,
    ) -> Result<Self, CacheError> {
        let records = CacheService::find_records_by_channel_id(channel.id)
            .await?
            .unwrap_or_default();
        let operator = Arc::new(FileOperator::new(
            tokio_runtime,
            write_concurrency,
            write_timeout,
            read_timeout,
        ));
        operator.init();

        Ok(Self {
            base_path,
            channel,
            records: Arc::new(RwLock::new(
                records
                    .into_iter()
                    .map(|r| (r.tag.clone(), r))
                    .collect::<HashMap<String, CacheRecordsModel>>(),
            )),
            operator,
            compression,
            image,
            write_timeout,
        })
    }

    pub fn build_file_path(&self, filename: &str) -> String {
        match self.channel.extension.as_ref() {
            Some(ext) => format!("{}/{}/{}.{}", self.base_path, self.channel.name, filename, ext),
            None => format!("{}/{}/{}", self.base_path, self.channel.name, filename),
        }
    }

    fn get_record(&self, tag: &str) -> Result<CacheRecordsModel, CacheError> {
        self.records
            .read()
            .get(tag)
            .cloned()
            .ok_or_else(|| CacheError::RecordNotExists(tag.to_string()))
    }

    fn transform_for_storage(
        &self,
        bytes: Bytes,
        file_type: FileType,
    ) -> Result<(Bytes, bool, Option<i64>), CacheError> {
        match file_type {
            FileType::Audio => Ok((bytes, false, None)),
            FileType::Image => match reencode_for_storage(
                &bytes,
                self.image.lossy_threshold_bytes,
                self.image.min_saved_ratio,
            ) {
                Ok(Some((reencoded, _lossy))) => {
                    Ok((Bytes::from(reencoded), false, Some(bytes.len() as i64)))
                }
                Ok(None) => Ok((bytes, false, None)),
                Err(e) => Err(CacheError::Image(e.to_string())),
            },
            FileType::Other => {
                if self.compression.should_compress(FileType::Other, bytes.len()) {
                    let compressed = compress_bytes(&bytes, self.compression.level)
                        .map_err(|e| CacheError::Compression(e.to_string()))?;
                    if saved_ratio(bytes.len(), compressed.len())
                        >= self.compression.min_compression_ratio
                    {
                        Ok((Bytes::from(compressed), true, Some(bytes.len() as i64)))
                    } else {
                        Ok((bytes, false, None))
                    }
                } else {
                    Ok((bytes, false, None))
                }
            }
        }
    }

    async fn insert_record(&self, record: &CacheRecordsModel) -> Result<CacheRecordsModel, CacheError> {
        let active = CacheRecordsActiveModel {
            id: ActiveValue::NotSet,
            tag: ActiveValue::Set(record.tag.clone()),
            filename: ActiveValue::Set(record.filename.clone()),
            sentence: ActiveValue::Set(record.sentence.clone()),
            channel_id: ActiveValue::Set(record.channel_id),
            compressed: ActiveValue::Set(record.compressed),
            original_size: ActiveValue::Set(record.original_size),
        };
        CacheService::insert_record(active)
            .await
            .map_err(|e| CacheError::ErrorForward(e.to_string()))
    }

    async fn update_record(
        &self,
        record: &CacheRecordsModel,
        id: i64,
    ) -> Result<CacheRecordsModel, CacheError> {
        let active = CacheRecordsActiveModel {
            id: ActiveValue::Set(id),
            tag: ActiveValue::Set(record.tag.clone()),
            filename: ActiveValue::Set(record.filename.clone()),
            sentence: ActiveValue::Set(record.sentence.clone()),
            channel_id: ActiveValue::Set(record.channel_id),
            compressed: ActiveValue::Set(record.compressed),
            original_size: ActiveValue::Set(record.original_size),
        };
        CacheService::update_record(active)
            .await
            .map_err(|e| CacheError::ErrorForward(e.to_string()))
    }

    async fn upsert_record(
        &self,
        record: &CacheRecordsModel,
        previous: Option<&CacheRecordsModel>,
    ) -> Result<CacheRecordsModel, CacheError> {
        match previous {
            Some(old) if old.id != 0 => self.update_record(record, old.id).await,
            _ => self.insert_record(record).await,
        }
    }

    fn restore_record(&self, tag: String, previous: Option<CacheRecordsModel>) {
        let mut records = self.records.write();
        match previous {
            Some(old) => {
                records.insert(tag, old);
            }
            None => {
                records.remove(&tag);
            }
        }
    }

    async fn commit_record(
        &self,
        tag: String,
        filename: String,
        path: String,
        sentence: String,
        compressed: bool,
        original_size: Option<i64>,
        completion: &WriteCompletion,
    ) -> Result<(), CacheError> {
        let record = CacheRecordsModel {
            id: 0,
            tag: tag.clone(),
            filename: filename.clone(),
            sentence,
            channel_id: self.channel.id,
            compressed,
            original_size,
        };
        let previous = self.records.write().insert(tag.clone(), record.clone());

        match self.operator.ensure(completion, self.write_timeout).await {
            Ok(()) => match self.upsert_record(&record, previous.as_ref()).await {
                Ok(model) => {
                    self.records.write().insert(tag.clone(), model);
                    if let Some(old) = previous {
                        if old.filename != filename {
                            let _ = tokio::fs::remove_file(self.build_file_path(&old.filename)).await;
                        }
                    }
                    Ok(())
                }
                Err(e) => {
                    let _ = tokio::fs::remove_file(&path).await;
                    self.restore_record(tag, previous);
                    Err(e)
                }
            },
            Err(e) => {
                self.restore_record(tag, previous);
                Err(e)
            }
        }
    }
}

async fn collect_stream(
    mut stream: BoxStream<'static, Result<Bytes, CacheError>>,
) -> Result<Bytes, CacheError> {
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk?);
    }
    Ok(Bytes::from(out))
}

impl AsyncFileCacheManager for MediaStoreManager {
    async fn cache(&self, tag: String, sentence: String, bytes: Bytes) -> Result<(), CacheError> {
        let file_type = self.channel.file_type;
        let (data, compressed, original_size) = self.transform_for_storage(bytes, file_type)?;

        let filename = Uuid::new_v4().to_string();
        let path = self.build_file_path(&filename);

        let completion = self
            .operator
            .write(path.clone(), data, WriteMode::Cover, Some(EnsureMode::SyncAll))
            .await?;

        self.commit_record(tag, filename, path, sentence, compressed, original_size, &completion)
            .await
    }

    async fn should_update(&self, tag: &String, new_sentence: &String) -> Result<bool, CacheError> {
        let records = self.records.read();
        match records.get(tag) {
            Some(record) => Ok(&record.sentence != new_sentence),
            None => Ok(true),
        }
    }

    async fn fetch(&self, tag: &String) -> Result<Vec<u8>, CacheError> {
        let record = self.get_record(tag)?;
        let path = self.build_file_path(&record.filename);
        let data = self.operator.read(&path).await?;
        if record.compressed {
            decompress_bytes(&data).map_err(|e| CacheError::Compression(e.to_string()))
        } else {
            Ok(data)
        }
    }

    async fn ensure_single(&self, tag: &String) -> Result<(), CacheError> {
        let _ = self.get_record(tag)?;
        Ok(())
    }

    async fn persist(&self) -> Result<(), CacheError> {
        Ok(())
    }

    async fn record(&self, tag: &String) -> Result<CacheRecordsModel, CacheError> {
        self.get_record(tag)
    }

    async fn path(&self, tag: &String) -> Result<String, CacheError> {
        let record = self.get_record(tag)?;
        Ok(self.build_file_path(&record.filename))
    }

    async fn store_stream(
        &self,
        tag: String,
        sentence: String,
        stream: BoxStream<'static, Result<Bytes, CacheError>>,
    ) -> Result<(), CacheError> {
        if self.channel.file_type == FileType::Other && self.compression.compress_other {
            let data = collect_stream(stream).await?;
            return self.cache(tag, sentence, data).await;
        }

        let filename = Uuid::new_v4().to_string();
        let path = self.build_file_path(&filename);
        let completion = self.operator.write_stream(path.clone(), stream).await?;

        self.commit_record(tag, filename, path, sentence, false, None, &completion)
            .await
    }

    async fn fetch_stream(
        &self,
        tag: &String,
    ) -> Result<BoxStream<'static, Result<Bytes, CacheError>>, CacheError> {
        let record = self.get_record(tag)?;
        let path = self.build_file_path(&record.filename);
        let file = self.operator.open_reader(&path).await?;

        if record.compressed {
            let decoder = GzipDecoder::new(BufReader::new(file));
            let stream = ReaderStream::new(decoder)
                .map(|r| r.map_err(|e| CacheError::Compression(e.to_string())));
            Ok(Box::pin(stream))
        } else {
            let stream = ReaderStream::new(file)
                .map(|r| r.map_err(|e| CacheError::IO(e.to_string())));
            Ok(Box::pin(stream))
        }
    }

    async fn fetch_scaled(
        &self,
        tag: &String,
        max_width: u32,
        max_height: u32,
    ) -> Result<Vec<u8>, CacheError> {
        let record = self.get_record(tag)?;
        let path = self.build_file_path(&record.filename);
        let data = self.operator.read(&path).await?;
        let fast = self.image.fast_resize;
        let quality = self.image.jpeg_quality;
        tokio::task::spawn_blocking(move || {
            scale_bytes(&data, max_width, max_height, fast, quality)
                .map_err(|e| CacheError::Image(e.to_string()))
        })
            .await
            .map_err(|e| CacheError::ErrorForward(e.to_string()))?
    }
}