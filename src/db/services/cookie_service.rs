use crate::db::initializer::{DB, DatabaseError};
use crate::db::models::preclude::*;
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveValue, ColumnTrait, EntityTrait, QueryFilter, TransactionTrait,
};
use std::collections::HashMap;

const ENCRYPTION_KEY: &str = "encryption_key";

pub struct CookieService {}

impl CookieService {
    pub async fn get_cookie(
        domain: &str,
        path: &str,
        name: &str,
    ) -> Result<Option<(CookieKeysModel, CookiesModel)>, DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();

        let key = CookieKeys::find()
            .filter(CookieKeysColumn::Domain.eq(domain))
            .filter(CookieKeysColumn::Path.eq(path))
            .filter(CookieKeysColumn::Name.eq(name))
            .one(db)
            .await?;
        let Some(key) = key else {
            return Ok(None);
        };

        let value = Cookies::find_by_key_id(key.id).one(db).await?;
        Ok(value.map(|value| (key, value)))
    }

    pub async fn get_cookies_by_domain(
        domain: &str,
    ) -> Result<Vec<(CookieKeysModel, CookiesModel)>, DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();

        let keys = CookieKeys::find()
            .filter(CookieKeysColumn::Domain.eq(domain))
            .all(db)
            .await?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }

        let key_ids = keys.iter().map(|key| key.id).collect::<Vec<i64>>();
        let values = Cookies::find()
            .filter(CookiesColumn::KeyId.is_in(&key_ids))
            .all(db)
            .await?;
        let mut values = values
            .into_iter()
            .map(|value| (value.key_id, value))
            .collect::<HashMap<i64, CookiesModel>>();

        Ok(keys
            .into_iter()
            .filter_map(|key| {
                values
                    .remove(&key.id)
                    .map(|value| (key, value))
            })
            .collect())
    }

    pub async fn load_all() -> Result<Vec<(CookieKeysModel, CookiesModel)>, DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();

        let values = Cookies::find().all(db).await?;
        if values.is_empty() {
            return Ok(Vec::new());
        }

        let key_ids = values.iter().map(|value| value.key_id).collect::<Vec<i64>>();
        let keys = CookieKeys::find()
            .filter(CookieKeysColumn::Id.is_in(&key_ids))
            .all(db)
            .await?;
        let keys = keys
            .into_iter()
            .map(|key| (key.id, key))
            .collect::<HashMap<i64, CookieKeysModel>>();

        Ok(values
            .into_iter()
            .filter_map(|value| {
                keys.get(&value.key_id)
                    .cloned()
                    .map(|key| (key, value))
            })
            .collect())
    }

    pub async fn upsert_cookie(
        key: CookieKeysActiveModel,
        mut value: CookiesActiveModel,
    ) -> Result<(), DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();
        let transaction = db.begin().await?;

        let domain = key.domain.clone().unwrap();
        let path = key.path.clone().unwrap();
        let name = key.name.clone().unwrap();

        let existing = CookieKeys::find()
            .filter(CookieKeysColumn::Domain.eq(&domain))
            .filter(CookieKeysColumn::Path.eq(&path))
            .filter(CookieKeysColumn::Name.eq(&name))
            .one(&transaction)
            .await?;

        let key_id = match existing {
            Some(key) => key.id,
            None => {
                let result = CookieKeys::insert(key)
                    .on_conflict(
                        OnConflict::columns([
                            CookieKeysColumn::Domain,
                            CookieKeysColumn::Path,
                            CookieKeysColumn::Name,
                        ])
                        .do_nothing()
                        .to_owned(),
                    )
                    .exec(&transaction)
                    .await?;
                if result.last_insert_id != 0 {
                    result.last_insert_id
                } else {
                    CookieKeys::find()
                        .filter(CookieKeysColumn::Domain.eq(&domain))
                        .filter(CookieKeysColumn::Path.eq(&path))
                        .filter(CookieKeysColumn::Name.eq(&name))
                        .one(&transaction)
                        .await?
                        .map(|key| key.id)
                        .ok_or_else(|| {
                            DatabaseError::ErrorForward(
                                "failed to resolve cookie key id".to_string(),
                            )
                        })?
                }
            }
        };

        value.key_id = ActiveValue::Set(key_id);
        Cookies::insert(value)
            .on_conflict(
                OnConflict::columns([CookiesColumn::KeyId])
                    .update_columns([
                        CookiesColumn::Encrypted,
                        CookiesColumn::ExpiresAt,
                        CookiesColumn::CreatedAt,
                        CookiesColumn::LastAccessAt,
                        CookiesColumn::Secure,
                        CookiesColumn::HttpOnly,
                        CookiesColumn::SameSite,
                    ])
                    .to_owned(),
            )
            .exec_without_returning(&transaction)
            .await?;

        transaction.commit().await?;
        Ok(())
    }

    pub async fn remove_cookie(domain: &str, path: &str, name: &str) -> Result<bool, DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();

        let key = CookieKeys::find()
            .filter(CookieKeysColumn::Domain.eq(domain))
            .filter(CookieKeysColumn::Path.eq(path))
            .filter(CookieKeysColumn::Name.eq(name))
            .one(db)
            .await?;
        let Some(key) = key else {
            return Ok(false);
        };

        let transaction = db.begin().await?;
        let result = CookieKeys::delete_by_id(key.id)
            .exec(&transaction)
            .await?;
        transaction.commit().await?;

        Ok(result.rows_affected == 1)
    }

    pub async fn clear_all() -> Result<(), DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();
        let transaction = db.begin().await?;
        CookieKeys::delete_many().exec(&transaction).await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn clear_expired(now: i64) -> Result<(), DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();

        let expired = Cookies::find()
            .filter(CookiesColumn::ExpiresAt.lte(now))
            .all(db)
            .await?;
        let key_ids = expired
            .iter()
            .map(|value| value.key_id)
            .collect::<Vec<i64>>();
        if key_ids.is_empty() {
            return Ok(());
        }

        let transaction = db.begin().await?;
        CookieKeys::delete_many()
            .filter(CookieKeysColumn::Id.is_in(key_ids))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn clear_session() -> Result<(), DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();

        let session = Cookies::find()
            .filter(CookiesColumn::ExpiresAt.is_null())
            .all(db)
            .await?;
        let key_ids = session
            .iter()
            .map(|value| value.key_id)
            .collect::<Vec<i64>>();
        if key_ids.is_empty() {
            return Ok(());
        }

        let transaction = db.begin().await?;
        CookieKeys::delete_many()
            .filter(CookieKeysColumn::Id.is_in(key_ids))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub async fn load_encryption_key() -> Result<Option<Vec<u8>>, DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();

        let meta = CookieMetas::find_by_id(ENCRYPTION_KEY.to_string())
            .one(db)
            .await?;
        Ok(meta.map(|meta| meta.value))
    }

    pub async fn save_encryption_key(key: &[u8]) -> Result<(), DatabaseError> {
        let db = DB.read().await;
        if db.is_none() {
            return Err(DatabaseError::NotInitialized);
        }
        let db = db.as_ref().unwrap();

        let active = CookieMetasActiveModel {
            key: ActiveValue::Set(ENCRYPTION_KEY.to_string()),
            value: ActiveValue::Set(key.to_vec()),
        };
        CookieMetas::insert(active)
            .on_conflict(
                OnConflict::columns([CookieMetasColumn::Key])
                    .update_columns([CookieMetasColumn::Value])
                    .to_owned(),
            )
            .exec_without_returning(db)
            .await?;
        Ok(())
    }
}
