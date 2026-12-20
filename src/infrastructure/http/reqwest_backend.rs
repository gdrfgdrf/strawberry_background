use crate::domain::models::cookie_models::{Cookie, CookieKey, SameSite};
use crate::domain::models::http_models::{
    HttpClientError, HttpEndpoint, HttpMethod, HttpResponse, HttpStreamResponse,
};
use crate::domain::traits::cookie_traits::CookieStore;
use crate::domain::traits::http_traits::{DecryptionProvider, EncryptionProvider, HttpClient};
use crate::infrastructure::http::cookie_backend::DatabaseCookieStore;
use crate::service::config::HttpConfig;
use crate::utils::progress_reader::AsyncProgressReader;
use crate::utils::url_component::extract_domain;
use arc_swap::ArcSwap;
use bytes::Bytes;
use chrono::Utc;
use futures_util::TryStreamExt;
use parking_lot::RwLock;
use reqwest::{Client, Method, Proxy, Response, Url};
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio_util::compat::FuturesAsyncReadCompatExt;
use tracing::{Level, span};

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(5),
        }
    }
}

#[derive(Clone)]
struct ClientBlueprint {
    connect_timeout: Duration,
    request_timeout: Duration,
    pool_idle_timeout: Duration,
    max_connections_per_host: usize,
    tls_danger_accept_invalid_hostnames: bool,
    tls_danger_accept_invalid_certs: bool,
    all_proxy: Option<String>,
    host_proxy: Vec<(String, String)>,
}

impl ClientBlueprint {
    fn from_config(config: &HttpConfig) -> Self {
        Self {
            connect_timeout: config.connect_timeout,
            request_timeout: config.request_timeout,
            pool_idle_timeout: config.pool_idle_timeout,
            max_connections_per_host: config.max_connections_per_host,
            tls_danger_accept_invalid_hostnames: config.tls_danger_accept_invalid_hostnames,
            tls_danger_accept_invalid_certs: config.tls_danger_accept_invalid_certs,
            all_proxy: config.all_proxy.clone(),
            host_proxy: config.host_proxy.clone().unwrap_or_default(),
        }
    }

    fn build_client(&self) -> Result<Client, HttpClientError> {
        let mut builder = Client::builder()
            .pool_idle_timeout(self.pool_idle_timeout)
            .connect_timeout(self.connect_timeout)
            .timeout(self.request_timeout)
            .tls_danger_accept_invalid_hostnames(self.tls_danger_accept_invalid_hostnames)
            .tls_danger_accept_invalid_certs(self.tls_danger_accept_invalid_certs)
            .pool_max_idle_per_host(self.max_connections_per_host);

        if let Some(all_proxy) = self.all_proxy.as_deref() {
            if !all_proxy.is_empty() {
                let proxy = Proxy::all(all_proxy)
                    .map_err(|e| HttpClientError::Configuration(format!("invalid proxy: {e}")))?;
                builder = builder.proxy(proxy);
            }
        }

        if !self.host_proxy.is_empty() {
            let host_proxy = self.host_proxy.clone();
            let proxy = Proxy::custom(move |url| {
                let host = url.host_str()?;
                for (target, proxy) in host_proxy.iter() {
                    if target == host {
                        if let Ok(proxy_url) = Url::parse(proxy) {
                            return Some(proxy_url);
                        }
                    }
                }
                None::<Url>
            });
            builder = builder.proxy(proxy);
        }

        builder
            .build()
            .map_err(|e| HttpClientError::Network(e.to_string()))
    }
}

pub struct ReqwestBackend {
    encryption_provider: RwLock<Option<Arc<dyn EncryptionProvider>>>,
    decryption_provider: RwLock<Option<Arc<dyn DecryptionProvider>>>,
    cookie_store: DatabaseCookieStore,
    client: ArcSwap<Client>,
    blueprint: RwLock<ClientBlueprint>,
    retry_policy: RwLock<RetryPolicy>,
    _session: span::Span,
}

impl ReqwestBackend {
    pub fn new(cookie_store: DatabaseCookieStore) -> Result<Self, HttpClientError> {
        let config = HttpConfig {
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            pool_idle_timeout: Duration::from_secs(90),
            max_connections_per_host: 100,
            cookie_config: None,
            encryption_provider: None,
            decryption_provider: None,
            all_proxy: None,
            host_proxy: None,
            tls_danger_accept_invalid_hostnames: false,
            tls_danger_accept_invalid_certs: false,
        };
        Self::from_blueprint(config, cookie_store)
    }

    pub fn with_parameters(
        config: HttpConfig,
        cookie_store: DatabaseCookieStore,
    ) -> Result<Self, HttpClientError> {
        Self::from_blueprint(config, cookie_store)
    }

    fn from_blueprint(
        config: HttpConfig,
        cookie_store: DatabaseCookieStore,
    ) -> Result<Self, HttpClientError> {
        let session = span!(Level::INFO, "reqwest-backend");
        let _ = session.enter();

        let blueprint = ClientBlueprint::from_config(&config);
        let client = blueprint.build_client()?;

        Ok(Self {
            encryption_provider: RwLock::new(config.encryption_provider),
            decryption_provider: RwLock::new(config.decryption_provider),
            cookie_store,
            client: ArcSwap::from_pointee(client),
            blueprint: RwLock::new(blueprint),
            retry_policy: RwLock::new(RetryPolicy::default()),
            _session: session,
        })
    }

    pub fn set_proxy(
        &self,
        all_proxy: Option<String>,
        host_proxy: Option<Vec<(String, String)>>,
    ) -> Result<(), HttpClientError> {
        let mut blueprint = self.blueprint.write();
        blueprint.all_proxy = all_proxy;
        blueprint.host_proxy = host_proxy.unwrap_or_default();
        let new_client = blueprint.build_client()?;
        self.client.store(Arc::new(new_client));
        tracing::info!("proxy reloaded");
        Ok(())
    }

    pub fn clear_proxy(&self) -> Result<(), HttpClientError> {
        self.set_proxy(None, None)
    }

    pub fn set_retry_policy(&self, policy: RetryPolicy) {
        *self.retry_policy.write() = policy;
    }

    fn convert_method(method: &HttpMethod) -> Method {
        match method {
            HttpMethod::Get => Method::GET,
            HttpMethod::Post => Method::POST,
            HttpMethod::Put => Method::PUT,
            HttpMethod::Delete => Method::DELETE,
        }
    }

    fn system_time_to_unix(system_time: Option<SystemTime>) -> Option<i64> {
        let system_time = system_time?;
        let duration = system_time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        Some(duration.as_secs() as i64)
    }

    #[tracing::instrument(skip(self, request_builder), parent = &self._session)]
    async fn inject_cookies(
        &self,
        url: &str,
        request_builder: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder, HttpClientError> {
        let cookies = self.cookie_store.get_for_url(url).await?;
        if cookies.is_empty() {
            return Ok(request_builder);
        }

        let cookie_header: String = cookies
            .iter()
            .map(|cookie| format!("{}={}", cookie.key.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ");
        println!("injected, url: {}, cookies: {}", url, cookie_header);

        Ok(request_builder.header(
            reqwest::header::COOKIE,
            reqwest::header::HeaderValue::from_str(&cookie_header).map_err(|e| {
                tracing::error!(error = %e, "build cookie header value error");
                HttpClientError::InvalidHeader(e.to_string())
            })?,
        ))
    }

    #[tracing::instrument(skip(self, response), parent = &self._session)]
    async fn extract_cookies(&self, response: &Response) -> Result<(), HttpClientError> {
        println!("extracting");
        let Some(host) = response.url().host_str() else {
            return Ok(());
        };
        println!("extracting, host: {}", host);
        let host = host.to_string();

        for cookie in response.cookies() {
            let first_same_site = if cookie.same_site_lax() {
                SameSite::Lax
            } else {
                SameSite::Strict
            };
            let second_same_site = if cookie.same_site_strict() {
                SameSite::Strict
            } else {
                SameSite::Lax
            };
            let same_site = (first_same_site == second_same_site).then_some(first_same_site);

            let now = Utc::now().timestamp();
            let domain = match cookie.domain() {
                Some(domain) => domain.to_string(),
                None => extract_domain(&host).unwrap_or_else(|_| host.clone()),
            };
            let path = cookie.path().map(|path| path.to_string()).unwrap_or_else(|| {
                let path = response.url().path();
                if path.is_empty() {
                    "/".to_string()
                } else {
                    path.to_string()
                }
            });
            println!("extracting, domain: {}, path: {}, name: {}, value: {}", domain, path, cookie.name(), cookie.value());

            let cookie = Cookie {
                key: CookieKey {
                    domain,
                    path,
                    name: cookie.name().to_string(),
                },
                value: cookie.value().to_string(),
                expires_at: Self::system_time_to_unix(cookie.expires()),
                created_at: now,
                last_access_at: now,
                secure: cookie.secure(),
                http_only: cookie.http_only(),
                same_site,
            };

            self.cookie_store.set(cookie).await?;
        }

        Ok(())
    }

    #[tracing::instrument(skip(self, endpoint), parent = &self._session)]
    async fn do_execute(&self, endpoint: &HttpEndpoint) -> Result<Response, HttpClientError> {
        let body = endpoint.body.as_ref();
        if body.is_some()
            && endpoint.requires_encryption
            && self.encryption_provider.read().is_none()
        {
            return Err(HttpClientError::Configuration(
                "no encryption provider".to_string(),
            ));
        }
        if body.is_some()
            && endpoint.requires_decryption
            && self.decryption_provider.read().is_none()
        {
            return Err(HttpClientError::Configuration(
                "no decryption provider".to_string(),
            ));
        }

        let method = Self::convert_method(&endpoint.method);
        let url = endpoint.build_url();
        let mut request_builder = self.client.load().request(method, &url);

        if let Some(headers) = endpoint.headers.as_ref() {
            for (key, value) in headers {
                request_builder = request_builder.header(key, value);
            }
        }
        if let Some(user_agent) = endpoint.user_agent.as_ref() {
            request_builder = request_builder.header(reqwest::header::USER_AGENT, user_agent);
        }
        if let Some(content_type) = endpoint.content_type.as_ref() {
            request_builder = request_builder.header(reqwest::header::CONTENT_TYPE, content_type);
        }

        if let Some(body) = body {
            let body: Bytes = if endpoint.requires_encryption {
                let encrypted = self
                    .encryption_provider
                    .read()
                    .as_ref()
                    .unwrap()
                    .encrypt(body)?;
                Bytes::from(encrypted)
            } else {
                body.clone()
            };
            request_builder = request_builder.body(body);
        }

        request_builder = self.inject_cookies(&url, request_builder).await?;

        let request = request_builder
            .timeout(endpoint.timeout)
            .build()
            .map_err(|e| HttpClientError::Configuration(e.to_string()))?;

        let response = self.client.load().execute(request).await.map_err(|e| {
            if e.is_timeout() {
                HttpClientError::Timeout(endpoint.timeout)
            } else {
                HttpClientError::Network(e.to_string())
            }
        })?;

        self.extract_cookies(&response).await?;

        Ok(response)
    }

    fn is_retryable(error: &HttpClientError) -> bool {
        matches!(
            error,
            HttpClientError::Network(_) | HttpClientError::Timeout(_)
        )
    }

    fn backoff(policy: &RetryPolicy, attempt: u32) -> Duration {
        let exp = attempt.saturating_sub(1).min(10);
        let millis = policy
            .base_delay
            .as_millis()
            .saturating_mul(1u128 << exp)
            .min(policy.max_delay.as_millis());
        Duration::from_millis(millis as u64)
    }

    async fn read_response_body(
        response: Response,
        requires_decryption: bool,
        decryption_provider: &RwLock<Option<Arc<dyn DecryptionProvider>>>,
    ) -> Result<HttpResponse, HttpClientError> {
        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();

        let mut body: Vec<u8> = match response.content_length() {
            Some(length) => {
                let stream = response
                    .bytes_stream()
                    .map_err(|e| std::io::Error::new(ErrorKind::Other, e.to_string()));
                let async_read = stream.into_async_read();
                let tokio_async_read = async_read.compat();
                let mut reader =
                    AsyncProgressReader::new(tokio_async_read, length, move |_, _, _| {});
                let mut buffer = Vec::with_capacity(length as usize);
                tokio::io::copy(&mut reader, &mut buffer)
                    .await
                    .map_err(|e| HttpClientError::Network(e.to_string()))?;
                buffer
            }
            None => response
                .bytes()
                .await
                .map_err(|e| HttpClientError::Network(e.to_string()))?
                .to_vec(),
        };

        if requires_decryption {
            let provider = decryption_provider.read();
            let provider = provider
                .as_ref()
                .ok_or_else(|| HttpClientError::Configuration("no decryption provider".to_string()))?;
            body = provider.decrypt(&body)?;
        }

        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

impl HttpClient for ReqwestBackend {
    fn set_encryption_provider(&mut self, encryption_provider: Arc<dyn EncryptionProvider>) {
        *self.encryption_provider.write() = Some(encryption_provider);
    }

    fn set_decryption_provider(&mut self, decryption_provider: Arc<dyn DecryptionProvider>) {
        *self.decryption_provider.write() = Some(decryption_provider);
    }

    fn remove_encryption_provider(&mut self) -> Option<Arc<dyn EncryptionProvider>> {
        self.encryption_provider.write().take()
    }

    fn remove_decryption_provider(&mut self) -> Option<Arc<dyn DecryptionProvider>> {
        self.decryption_provider.write().take()
    }

    #[tracing::instrument(skip(self, endpoint), parent = &self._session)]
    async fn execute(&self, endpoint: HttpEndpoint) -> Result<HttpResponse, HttpClientError> {
        let requires_decryption = endpoint.requires_decryption;
        let policy = *self.retry_policy.read();
        let mut last_error: Option<HttpClientError> = None;

        for attempt in 0..=policy.max_retries {
            match self.do_execute(&endpoint).await {
                Ok(response) => {
                    if response.status().is_server_error() && attempt < policy.max_retries {
                        last_error = Some(HttpClientError::Network(format!(
                            "server returned {}",
                            response.status()
                        )));
                        tracing::warn!(
                            attempt = attempt + 1,
                            error = %last_error.as_ref().unwrap(),
                            "server error, retrying"
                        );
                        tokio::time::sleep(Self::backoff(&policy, attempt + 1)).await;
                        continue;
                    }
                    return Self::read_response_body(
                        response,
                        requires_decryption,
                        &self.decryption_provider,
                    )
                    .await;
                }
                Err(error) => {
                    if !Self::is_retryable(&error) || attempt == policy.max_retries {
                        return Err(error);
                    }
                    tracing::warn!(attempt = attempt + 1, error = %error, "retrying request");
                    last_error = Some(error);
                    tokio::time::sleep(Self::backoff(&policy, attempt + 1)).await;
                }
            }
        }

        Err(last_error.unwrap_or_else(|| {
            HttpClientError::Network("request failed after retries".to_string())
        }))
    }

    #[tracing::instrument(skip(self, endpoint), parent = &self._session)]
    async fn execute_stream(
        &self,
        endpoint: HttpEndpoint,
    ) -> Result<HttpStreamResponse, HttpClientError> {
        let policy = *self.retry_policy.read();
        let mut last_error: Option<HttpClientError> = None;

        let mut response: Option<Response> = None;
        for attempt in 0..=policy.max_retries {
            match self.do_execute(&endpoint).await {
                Ok(resp) => {
                    if resp.status().is_server_error() && attempt < policy.max_retries {
                        last_error = Some(HttpClientError::Network(format!(
                            "server returned {}",
                            resp.status()
                        )));
                        tracing::warn!(
                            attempt = attempt + 1,
                            error = %last_error.as_ref().unwrap(),
                            "server error, retrying stream"
                        );
                        tokio::time::sleep(Self::backoff(&policy, attempt + 1)).await;
                        continue;
                    }
                    response = Some(resp);
                    break;
                }
                Err(error) => {
                    if !Self::is_retryable(&error) || attempt == policy.max_retries {
                        return Err(error);
                    }
                    tracing::warn!(attempt = attempt + 1, error = %error, "retrying stream request");
                    last_error = Some(error);
                    tokio::time::sleep(Self::backoff(&policy, attempt + 1)).await;
                }
            }
        }

        let response = response.ok_or_else(|| {
            last_error
                .unwrap_or_else(|| HttpClientError::Network("stream request failed".to_string()))
        })?;

        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        let content_length = response.content_length();

        let stream = response
            .bytes_stream()
            .map_err(|e| HttpClientError::Network(e.to_string()))
            .inspect_err(|e| {
                tracing::error!(error = %e, "read response stream error");
            });

        Ok(HttpStreamResponse {
            status,
            headers,
            content_length,
            stream: Box::pin(stream),
        })
    }
}
