use crate::db::models::preclude::{
    CookiesActiveModel, CookiesModel, CookieKeysActiveModel, CookieKeysModel, DbSameSite,
};
use crate::db::services::cookie_service::CookieService;
use crate::domain::models::cookie_models::{Cookie, CookieError, CookieKey, SameSite};
use crate::domain::traits::cookie_traits::CookieStore;
use crate::infrastructure::http::cookie_crypto::CookieCrypto;
use crate::service::config::CookieConfig;
use crate::utils::url_component::extract_domain;
use chrono::Utc;
use dashmap::DashMap;
use sea_orm::ActiveValue;
use tracing::{Level, span, Span};
use url::Url;

pub struct DatabaseCookieStore {
    crypto: CookieCrypto,
    cookies: DashMap<CookieKey, Cookie>,
    _session: Span,
}

impl DatabaseCookieStore {
    pub async fn new(config: CookieConfig) -> Result<Self, CookieError> {
        let session = span!(Level::INFO, "cookie-store");
        let _ = session.enter();

        let key = Self::resolve_key(config.encryption_key).await?;
        let crypto = CookieCrypto::new(&key);

        let store = Self {
            crypto,
            cookies: DashMap::new(),
            _session: session,
        };

        store.load().await?;

        for cookie in config.initial_cookies.unwrap_or_default() {
            store.set(cookie).await?;
        }

        Ok(store)
    }

    async fn resolve_key(provided: Option<[u8; 32]>) -> Result<[u8; 32], CookieError> {
        if let Some(key) = provided {
            return Ok(key);
        }

        match CookieService::load_encryption_key().await {
            Ok(Some(stored)) if stored.len() == 32 => {
                let mut key = [0u8; 32];
                key.copy_from_slice(&stored);
                Ok(key)
            }
            _ => {
                let key = CookieCrypto::generate_key();
                CookieService::save_encryption_key(&key)
                    .await
                    .map_err(|e| CookieError::ErrorForward(e.to_string()))?;
                Ok(key)
            }
        }
    }

    fn now() -> i64 {
        Utc::now().timestamp()
    }

    fn decode_cookie(
        crypto: &CookieCrypto,
        key: CookieKeysModel,
        value: CookiesModel,
    ) -> Result<Cookie, CookieError> {
        let plain = crypto.decrypt(&value.encrypted)?;
        let plain = String::from_utf8(plain)
            .map_err(|e| CookieError::Serialization(e.to_string()))?;
        Ok(Cookie {
            key: CookieKey {
                domain: key.domain,
                path: key.path,
                name: key.name,
            },
            value: plain,
            expires_at: value.expires_at,
            created_at: value.created_at,
            last_access_at: value.last_access_at,
            secure: value.secure,
            http_only: value.http_only,
            same_site: value.same_site.map(to_domain_same_site),
        })
    }

    fn domain_matches(cookie_domain: &str, host: &str) -> bool {
        if let Some(stripped) = cookie_domain.strip_prefix('.') {
            host == stripped || host.ends_with(&format!(".{stripped}"))
        } else {
            host == cookie_domain
        }
    }

    fn path_matches(cookie_path: &str, request_path: &str) -> bool {
        if cookie_path.is_empty() || cookie_path == "/" {
            return true;
        }
        if request_path.starts_with(cookie_path) {
            let rest = &request_path[cookie_path.len()..];
            return rest.is_empty() || rest.starts_with('/');
        }
        false
    }

    fn secure_matches(cookie: &Cookie, url: &str) -> bool {
        !cookie.secure || url.starts_with("https://")
    }
}

fn to_domain_same_site(site: DbSameSite) -> SameSite {
    match site {
        DbSameSite::Strict => SameSite::Strict,
        DbSameSite::Lax => SameSite::Lax,
        DbSameSite::None => SameSite::None,
    }
}

fn to_db_same_site(site: SameSite) -> DbSameSite {
    match site {
        SameSite::Strict => DbSameSite::Strict,
        SameSite::Lax => DbSameSite::Lax,
        SameSite::None => DbSameSite::None,
    }
}

impl CookieStore for DatabaseCookieStore {
    #[tracing::instrument(skip(self), parent = &self._session)]
    async fn get(&self, key: &CookieKey) -> Result<Option<Cookie>, CookieError> {
        let now = Self::now();

        if let Some(entry) = self.cookies.get(key) {
            let cookie = entry.value().clone();
            if cookie.is_expired(now) {
                drop(entry);
                self.evict(key).await?;
                return Ok(None);
            }
            return Ok(Some(cookie));
        }

        let pair = CookieService::get_cookie(&key.domain, &key.path, &key.name)
            .await
            .map_err(|e| CookieError::ErrorForward(e.to_string()))?;
        let Some((key_model, value_model)) = pair else {
            return Ok(None);
        };

        let cookie = Self::decode_cookie(&self.crypto, key_model, value_model)?;
        if cookie.is_expired(now) {
            let _ = CookieService::remove_cookie(&key.domain, &key.path, &key.name).await;
            return Ok(None);
        }

        self.cookies.insert(key.clone(), cookie.clone());
        Ok(Some(cookie))
    }

    #[tracing::instrument(skip(self, cookie), parent = &self._session)]
    async fn set(&self, cookie: Cookie) -> Result<(), CookieError> {
        println!("setting, value: {}", cookie.value);
        let encrypted = self.crypto.encrypt(cookie.value.as_bytes())?;

        let key = CookieKeysActiveModel {
            id: ActiveValue::NotSet,
            domain: ActiveValue::Set(cookie.key.domain.clone()),
            path: ActiveValue::Set(cookie.key.path.clone()),
            name: ActiveValue::Set(cookie.key.name.clone()),
        };
        let value = CookiesActiveModel {
            id: ActiveValue::NotSet,
            key_id: ActiveValue::NotSet,
            encrypted: ActiveValue::Set(encrypted),
            expires_at: ActiveValue::Set(cookie.expires_at),
            created_at: ActiveValue::Set(cookie.created_at),
            last_access_at: ActiveValue::Set(cookie.last_access_at),
            secure: ActiveValue::Set(cookie.secure),
            http_only: ActiveValue::Set(cookie.http_only),
            same_site: ActiveValue::Set(cookie.same_site.map(to_db_same_site)),
        };

        println!("setting, upserting");
        CookieService::upsert_cookie(key, value)
            .await
            .map_err(|e| CookieError::ErrorForward(e.to_string()))?;

        self.cookies.insert(cookie.key.clone(), cookie);
        Ok(())
    }

    #[tracing::instrument(skip(self), parent = &self._session)]
    async fn remove(&self, key: &CookieKey) -> Result<(), CookieError> {
        CookieService::remove_cookie(&key.domain, &key.path, &key.name)
            .await
            .map_err(|e| CookieError::ErrorForward(e.to_string()))?;
        self.cookies.remove(key);
        Ok(())
    }

    #[tracing::instrument(skip(self), parent = &self._session)]
    async fn get_for_domain(&self, domain: &str) -> Result<Vec<Cookie>, CookieError> {
        let now = Self::now();
        let mut expired = Vec::new();
        let mut result = Vec::new();

        for entry in self.cookies.iter() {
            let cookie = entry.value();
            if cookie.key.domain != domain {
                continue;
            }
            if cookie.is_expired(now) {
                expired.push(cookie.key.clone());
            } else {
                result.push(cookie.clone());
            }
        }

        for key in expired {
            self.evict(&key).await?;
        }

        Ok(result)
    }

    #[tracing::instrument(skip(self), parent = &self._session)]
    async fn get_for_url(&self, url: &str) -> Result<Vec<Cookie>, CookieError> {
        let Ok(host) = extract_domain(url) else {
            return Ok(Vec::new());
        };
        let path = Url::parse(url)
            .map(|u| u.path().to_string())
            .unwrap_or_else(|_| "/".to_string());
        let now = Self::now();
        let mut expired = Vec::new();
        let mut result = Vec::new();

        for entry in self.cookies.iter() {
            let cookie = entry.value();
            if cookie.is_expired(now) {
                expired.push(cookie.key.clone());
                continue;
            }
            if !Self::domain_matches(&cookie.key.domain, &host) {
                continue;
            }
            if !Self::path_matches(&cookie.key.path, &path) {
                continue;
            }
            if !Self::secure_matches(cookie, url) {
                continue;
            }
            result.push(cookie.clone());
        }

        for key in expired {
            self.evict(&key).await?;
        }

        Ok(result)
    }

    #[tracing::instrument(skip(self), parent = &self._session)]
    async fn clear_all(&self) -> Result<(), CookieError> {
        CookieService::clear_all()
            .await
            .map_err(|e| CookieError::ErrorForward(e.to_string()))?;
        self.cookies.clear();
        Ok(())
    }

    #[tracing::instrument(skip(self), parent = &self._session)]
    async fn clear_expired(&self) -> Result<(), CookieError> {
        let now = Self::now();
        CookieService::clear_expired(now)
            .await
            .map_err(|e| CookieError::ErrorForward(e.to_string()))?;

        let expired = self
            .cookies
            .iter()
            .filter(|entry| entry.value().is_expired(now))
            .map(|entry| entry.key().clone())
            .collect::<Vec<CookieKey>>();
        for key in expired {
            self.cookies.remove(&key);
        }
        Ok(())
    }

    #[tracing::instrument(skip(self), parent = &self._session)]
    async fn persist(&self) -> Result<(), CookieError> {
        Ok(())
    }

    #[tracing::instrument(skip(self), parent = &self._session)]
    async fn load(&self) -> Result<(), CookieError> {
        let _ = CookieService::clear_session().await;
        let now = Self::now();
        let _ = CookieService::clear_expired(now).await;

        let all = CookieService::load_all()
            .await
            .map_err(|e| CookieError::ErrorForward(e.to_string()))?;

        for (key, value) in all {
            if let Ok(cookie) = Self::decode_cookie(&self.crypto, key, value) {
                if !cookie.is_expired(now) {
                    self.cookies.insert(cookie.key.clone(), cookie);
                }
            }
        }

        Ok(())
    }
}

impl DatabaseCookieStore {
    async fn evict(&self, key: &CookieKey) -> Result<(), CookieError> {
        let _ = CookieService::remove_cookie(&key.domain, &key.path, &key.name).await;
        self.cookies.remove(key);
        Ok(())
    }
}
