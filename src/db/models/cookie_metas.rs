use sea_orm::entity::prelude::*;

#[sea_orm::model]
#[derive(Clone, Debug, Eq, Hash, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "cookie_metas")]
pub struct Model {
    #[sea_orm(primary_key, column_type = "Text")]
    pub key: String,
    #[sea_orm(column_type = "Blob")]
    pub value: Vec<u8>,
}

impl ActiveModelBehavior for ActiveModel {}
