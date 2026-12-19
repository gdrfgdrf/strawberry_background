use rkyv::{Archive, Deserialize, Serialize, bytecheck::CheckBytes};
use tokio::sync::watch;

#[derive(Archive, Deserialize, Serialize, Debug, PartialEq, CheckBytes)]
pub struct CacheChannel {
    pub name: String,
    pub extension: Option<String>,
    pub records: Vec<CacheRecord>,
}

#[derive(Archive, Deserialize, Serialize, Debug, PartialEq, CheckBytes, Clone)]
pub struct CacheRecord {
    pub tag: String,
    pub filename: String,
    pub size: usize,
    pub sentence: String
}

#[derive(Clone)]
pub struct WriteCompletion {
    state: watch::Sender<Option<Result<(), CacheError>>>,
}

impl WriteCompletion {
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(None);
        Self { state: tx }
    }

    pub(crate) fn complete(&self, result: Result<(), CacheError>) {
        let _ = self.state.send(Some(result));
    }

    pub async fn wait(&self) -> Result<(), CacheError> {
        let mut rx = self.state.subscribe();
        if rx.borrow().is_some() {
            return rx.borrow().as_ref().unwrap().clone();
        }
        if rx.wait_for(|v| v.is_some()).await.is_err() {
            return Err(CacheError::Closed);
        }
        rx.borrow().as_ref().unwrap().clone()
    }
}

impl Default for WriteCompletion {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum CacheError {
    #[error("Rkv Not Initialized")]
    RkvNotInitialized,
    #[error("IO Error: {0}")]
    IO(String),
    #[error("File Not Submitted: {0}")]
    FileNotSubmitted(String),
    #[error("Channel Not Exists: {0}")]
    ChannelNotExists(String),
    #[error("Record Not Exists: {0}")]
    RecordNotExists(String),
    #[error("Timeout: {0}")]
    Timeout(String),
    #[error("Error Forwarding: {0}")]
    ErrorForward(String),
    #[error("Compression Error: {0}")]
    Compression(String),
    #[error("Image Error: {0}")]
    Image(String),
    #[error("Media store is closed")]
    Closed,
}