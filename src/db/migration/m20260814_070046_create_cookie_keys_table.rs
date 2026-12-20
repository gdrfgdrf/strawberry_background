use sea_orm_migration::{prelude::*, schema::*};

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20260814_070046_create_cookie_keys_table"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table("cookie_keys")
                    .if_not_exists()
                    .col(big_integer("id").primary_key().auto_increment())
                    .col(text("domain"))
                    .col(text("path"))
                    .col(text("name"))
                    .index(
                        Index::create()
                            .name("cookie_keys_unique")
                            .col("domain")
                            .col("path")
                            .col("name")
                            .unique(),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table("cookie_keys").if_exists().to_owned())
            .await
    }
}
