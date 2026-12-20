use crate::domain::models::cookie_models::{Cookie, CookieError, CookieKey};

pub trait CookieStore: Send + Sync {
    async fn get(&self, key: &CookieKey) -> Result<Option<Cookie>, CookieError>;

    async fn set(&self, cookie: Cookie) -> Result<(), CookieError>;

    async fn remove(&self, key: &CookieKey) -> Result<(), CookieError>;

    async fn get_for_domain(&self, domain: &str) -> Result<Vec<Cookie>, CookieError>;

    async fn get_for_url(&self, url: &str) -> Result<Vec<Cookie>, CookieError>;

    async fn clear_all(&self) -> Result<(), CookieError>;

    async fn clear_expired(&self) -> Result<(), CookieError>;

    async fn persist(&self) -> Result<(), CookieError>;

    async fn load(&self) -> Result<(), CookieError>;
}
