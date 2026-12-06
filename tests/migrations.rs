//! Checks the startup migration (`db::migrate`), which the server runs on
//! every start against a database that may already be migrated.

use finance_management_backend::db;
use sqlx::PgPool;

#[sqlx::test(migrations = false)]
async fn startup_migration_can_run_repeatedly(pool: PgPool) {
    db::migrate(&pool)
        .await
        .expect("first run creates the schema");
    db::migrate(&pool).await.expect("second run is a no-op");

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = 'public' ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(tables, ["incomes", "invoices"]);
}
