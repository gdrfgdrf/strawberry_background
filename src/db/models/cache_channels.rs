use sea_orm::entity::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Hash)]
#[sea_orm(rs_type = "u32", db_type = "Integer")]
pub enum FileType {
    Audio = 0,
    Image = 1,
    Other = 2,
}

impl FileType {
    pub fn from_i32(value: i32) -> Self {
        match value {
            0 => FileType::Audio,
            1 => FileType::Image,
            _ => FileType::Other,
        }
    }
}

#[sea_orm::model]
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "cache_channels")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique, column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub extension: Option<String>,
    pub file_type: FileType,

    #[sea_orm(has_many)]
    pub records: HasMany<super::cache_records::Entity>
}

impl ActiveModelBehavior for ActiveModel {}