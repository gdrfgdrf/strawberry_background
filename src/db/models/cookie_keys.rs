use sea_orm::entity::prelude::*;

#[sea_orm::model]
#[derive(Clone, Debug, Eq, Hash, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "cookie_keys")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(column_type = "Text", unique_key = "cookie_keys_unique")]
    pub domain: String,
    #[sea_orm(column_type = "Text", unique_key = "cookie_keys_unique")]
    pub path: String,
    #[sea_orm(column_type = "Text", unique_key = "cookie_keys_unique")]
    pub name: String,
}

impl ActiveModelBehavior for ActiveModel {}
