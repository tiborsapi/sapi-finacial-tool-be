use anyhow::Result;
use sqlx::{Pool, Postgres};

const MIGRATIONS: &[&str] = &[
    include_str!("../../migrations/0001_create_incomes.sql"),
    include_str!("../../migrations/0002_add_income_currency.sql"),
    include_str!("../../migrations/0003_create_exchange_rates.sql"),
];

pub async fn connect(database_url: &str) -> Result<Pool<Postgres>> {
    let pool = sqlx::PgPool::connect(database_url).await?;
    Ok(pool)
}

pub async fn migrate(pool: &Pool<Postgres>) -> Result<()> {
    for migration in MIGRATIONS {
        sqlx::raw_sql(migration).execute(pool).await?;
    }
    Ok(())
}
