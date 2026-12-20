use crate::domain::models::cookie_models::CookieError;
use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};

const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

pub struct CookieCrypto {
    cipher: Aes256Gcm,
}

impl CookieCrypto {
    pub fn new(key: &[u8; 32]) -> Self {
        let key = Key::<Aes256Gcm>::from_slice(key);
        Self {
            cipher: Aes256Gcm::new(key),
        }
    }

    pub fn generate_key() -> [u8; 32] {
        let key = Aes256Gcm::generate_key(&mut OsRng);
        key.into()
    }

    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, CookieError> {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let ciphertext = self
            .cipher
            .encrypt(&nonce, plaintext)
            .map_err(|e| CookieError::Crypto(e.to_string()))?;
        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub fn decrypt(&self, data: &[u8]) -> Result<Vec<u8>, CookieError> {
        if data.len() < NONCE_LEN + TAG_LEN {
            return Err(CookieError::Crypto("ciphertext too short".to_string()));
        }
        let (nonce, ciphertext) = data.split_at(NONCE_LEN);
        let nonce = Nonce::from_slice(nonce);
        self.cipher
            .decrypt(nonce, ciphertext)
            .map_err(|e| CookieError::Crypto(e.to_string()))
    }
}