use crate::domain::models::file_cache_models::{CacheError, WriteCompletion};
use crate::domain::models::storage_models::{EnsureMode, WriteMode};
use crate::domain::traits::file_cache_traits::AsyncFileOperator;
use crate::utils::async_priority_queue::AsyncPriorityQueue;
use bytes::Bytes;
use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use parking_lot::{Mutex, RwLock};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;
use tokio::fs::OpenOptions;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::runtime::Runtime;
use tokio::sync::Semaphore;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

const PRIORITY_NORMAL: u8 = 0;

pub enum WriteTaskKind {
    Bytes(Arc<Bytes>),
    Stream(BoxStream<'static, Result<Bytes, CacheError>>),
}

pub struct WriteTask {
    pub path: String,
    pub kind: WriteTaskKind,
    pub write_mode: WriteMode,
    pub ensure_mode: Option<EnsureMode>,
    sequence: u64,
    priority: AtomicU8,
    completion: WriteCompletion,
}

impl Ord for WriteTask {
    fn cmp(&self, other: &Self) -> Ordering {
        let p = self
            .priority
            .load(AtomicOrdering::Relaxed)
            .cmp(&other.priority.load(AtomicOrdering::Relaxed));
        if p != Ordering::Equal {
            return p;
        }
        other.sequence.cmp(&self.sequence)
    }
}

impl PartialOrd for WriteTask {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for WriteTask {
    fn eq(&self, other: &Self) -> bool {
        self.sequence == other.sequence
    }
}

impl Eq for WriteTask {}

pub struct FileOperator {
    tokio_runtime: Arc<Runtime>,
    queue: Arc<AsyncPriorityQueue<WriteTask>>,
    stash: Arc<RwLock<HashMap<String, Arc<Bytes>>>>,
    write_tasks: Arc<Mutex<JoinSet<()>>>,
    handle: Mutex<Option<JoinHandle<()>>>,
    cancellation: CancellationToken,
    write_concurrency: usize,
    write_timeout: Duration,
    read_timeout: Duration,
    sequence: AtomicU64,
}

impl FileOperator {
    pub fn new(
        tokio_runtime: Arc<Runtime>,
        write_concurrency: usize,
        write_timeout: Duration,
        read_timeout: Duration,
    ) -> Self {
        Self {
            tokio_runtime,
            queue: Arc::new(AsyncPriorityQueue::with_capacity(128)),
            stash: Arc::new(RwLock::new(HashMap::new())),
            write_tasks: Arc::new(Mutex::new(JoinSet::new())),
            handle: Mutex::new(None),
            cancellation: CancellationToken::new(),
            write_concurrency,
            write_timeout,
            read_timeout,
            sequence: AtomicU64::new(0),
        }
    }

    pub fn init(&self) {
        let queue = self.queue.clone();
        let stash = self.stash.clone();
        let write_tasks = self.write_tasks.clone();
        let cancellation = self.cancellation.clone();
        let concurrency = self.write_concurrency;
        let write_timeout = self.write_timeout;

        *self.handle.lock() = Some(self.tokio_runtime.spawn(async move {
            let semaphore = Arc::new(Semaphore::new(concurrency));
            cancellation
                .run_until_cancelled(async {
                    loop {
                        let task = queue.pop().await;
                        let stash = stash.clone();
                        let semaphore = semaphore.clone();

                        let mut tasks = write_tasks.lock();
                        while let Some(joined) = tasks.try_join_next() {
                            if let Err(e) = joined {
                                tracing::error!(error = %e, "write task panicked");
                            }
                        }
                        tasks.spawn(async move {
                            let _permit = semaphore.acquire_owned().await;
                            let (path, is_bytes, result) =
                                Self::execute_write_owned(task, write_timeout).await;
                            if is_bytes && result.is_ok() {
                                stash.write().remove(&path);
                            }
                        });
                    }
                })
                .await;
        }));
    }

    async fn ensure_parent_dir(path: &str) -> Result<(), CacheError> {
        if let Some(parent) = Path::new(path).parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        Ok(())
    }

    async fn write_bytes_to_disk(
        path: &str,
        bytes: &Bytes,
        mode: WriteMode,
        ensure: Option<EnsureMode>,
        dur: Duration,
    ) -> Result<(), CacheError> {
        Self::ensure_parent_dir(path).await?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(mode == WriteMode::Append)
            .write(mode == WriteMode::Cover)
            .truncate(mode == WriteMode::Cover)
            .open(path)
            .await?;
        timeout(dur, file.write_all(bytes)).await??;
        if let Some(ensure_mode) = ensure {
            match ensure_mode {
                EnsureMode::Flush => timeout(dur, file.flush()).await??,
                EnsureMode::SyncData => timeout(dur, file.sync_data()).await??,
                EnsureMode::SyncAll => timeout(dur, file.sync_all()).await??,
            }
        }
        Ok(())
    }

    async fn write_stream_to_disk(
        path: &str,
        stream: &mut BoxStream<'static, Result<Bytes, CacheError>>,
        dur: Duration,
    ) -> Result<(), CacheError> {
        Self::ensure_parent_dir(path).await?;
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .await?;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            timeout(dur, file.write_all(&chunk)).await??;
        }
        timeout(dur, file.flush()).await??;
        Ok(())
    }

    async fn execute_write_owned(
        task: WriteTask,
        dur: Duration,
    ) -> (String, bool, Result<(), CacheError>) {
        let is_bytes = matches!(&task.kind, WriteTaskKind::Bytes(_));
        let path = task.path.clone();
        let WriteTask {
            kind,
            path: p,
            write_mode,
            ensure_mode,
            completion,
            ..
        } = task;

        let result = match kind {
            WriteTaskKind::Bytes(bytes) => {
                Self::write_bytes_to_disk(&p, bytes.as_ref(), write_mode, ensure_mode, dur).await
            }
            WriteTaskKind::Stream(mut stream) => {
                Self::write_stream_to_disk(&p, &mut stream, dur).await
            }
        };
        completion.complete(result.clone());
        (path, is_bytes, result)
    }

    pub async fn open_reader(&self, path: &str) -> Result<tokio::fs::File, CacheError> {
        Ok(OpenOptions::new().read(true).open(path).await?)
    }
}

impl AsyncFileOperator for FileOperator {
    async fn write(
        &self,
        path: String,
        bytes: Bytes,
        write_mode: WriteMode,
        ensure_mode: Option<EnsureMode>,
    ) -> Result<WriteCompletion, CacheError> {
        let data = Arc::new(bytes);
        self.stash.write().insert(path.clone(), data.clone());

        let task = WriteTask {
            path,
            kind: WriteTaskKind::Bytes(data),
            write_mode,
            ensure_mode,
            sequence: self.sequence.fetch_add(1, AtomicOrdering::Relaxed),
            priority: AtomicU8::new(PRIORITY_NORMAL),
            completion: WriteCompletion::new(),
        };
        let completion = task.completion.clone();
        self.queue.push(task).await;
        Ok(completion)
    }

    async fn write_stream(
        &self,
        path: String,
        stream: BoxStream<'static, Result<Bytes, CacheError>>,
    ) -> Result<WriteCompletion, CacheError> {
        let task = WriteTask {
            path,
            kind: WriteTaskKind::Stream(stream),
            write_mode: WriteMode::Cover,
            ensure_mode: Some(EnsureMode::Flush),
            sequence: self.sequence.fetch_add(1, AtomicOrdering::Relaxed),
            priority: AtomicU8::new(PRIORITY_NORMAL),
            completion: WriteCompletion::new(),
        };
        let completion = task.completion.clone();
        self.queue.push(task).await;
        Ok(completion)
    }

    async fn read(&self, path: &String) -> Result<Vec<u8>, CacheError> {
        if let Some(bytes) = self.stash.read().get(path).cloned() {
            return Ok(bytes.as_ref().to_vec());
        }

        let mut file = OpenOptions::new().read(true).open(path).await?;
        let size = file.metadata().await?.len();
        let mut buf = Vec::with_capacity(size as usize);
        timeout(self.read_timeout, file.read_to_end(&mut buf)).await??;
        Ok(buf)
    }

    async fn read_stream(
        &self,
        path: &String,
    ) -> Result<BoxStream<'static, Result<Bytes, CacheError>>, CacheError> {
        let file = OpenOptions::new().read(true).open(path).await?;
        let stream = ReaderStream::new(file).map(|r| r.map_err(|e| CacheError::IO(e.to_string())));
        Ok(Box::pin(stream))
    }

    async fn ensure(
        &self,
        completion: &WriteCompletion,
        dur: Duration,
    ) -> Result<(), CacheError> {
        timeout(dur, completion.wait()).await?
    }
}

impl Drop for FileOperator {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.write_tasks.lock().abort_all();
    }
}
