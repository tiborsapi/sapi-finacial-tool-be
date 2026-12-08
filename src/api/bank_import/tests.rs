//! HTTP-level tests of the bank import API: the real router against a real,
//! throwaway PostgreSQL database per test (see `api/tests.rs` for how to run them).
//! All names and amounts are made up.

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;

async fn app(pool: PgPool) -> Router {
    crate::db::migrate(&pool).await.unwrap();
    crate::api::app(pool)
}

async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    // axum answers malformed JSON with a plain-text message
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, value)
}

async fn get(app: &Router, uri: &str) -> Value {
    let (status, value) = call(app, Method::GET, uri, None).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value
}

fn row(
    direction: &str,
    date: &str,
    cents: i64,
    name: &str,
    category: &str,
    bank_ref: &str,
) -> Value {
    json!({
        "direction": direction, "received_on": date, "amount_cents": cents, "name": name,
        "note": null, "bank_category": category, "bank_ref": bank_ref
    })
}

/// A statement with one salary (in) and two card payments (out).
fn import_body() -> Value {
    json!({
        "file_name": "made-up-statement.pdf",
        "period_from": "2026-01-01", "period_to": "2026-01-31",
        "rows_read": 4, "left_out": 1, "already_present": 0,
        "days_checked": 3, "days_mismatched": 0,
        "rows": [
            row("in", "2026-01-10", 420_050, "Example Employer", "salary", "R-SAL"),
            row("out", "2026-01-05", 1_000, "Example Market", "groceries", "R-1"),
            row("out", "2026-01-06", 4_250, "Example Pizza", "eating", "R-2"),
        ],
        "learned": [{ "key": "out=EXAMPLE PIZZA", "direction": "out", "bank_category": "eating" }],
        "deposits": [],
        "renames": []
    })
}

async fn import(app: &Router, body: Value) -> Value {
    let (status, batch) = call(app, Method::POST, "/api/imports", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{batch}");
    batch
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(pool)
        .await
        .unwrap()
}

macro_rules! db_test {
    ($name:ident, $body:expr) => {
        #[sqlx::test(migrations = false)]
        #[ignore = "needs DATABASE_URL"]
        async fn $name(pool: PgPool) {
            let app = app(pool.clone()).await;
            ($body)(app, pool).await;
        }
    };
}

// ---------------------------------------------------------------- import

db_test!(
    import_saves_rows_as_incomes_and_expenses_in_lei,
    |app: Router, pool: PgPool| async move {
        let batch = import(&app, import_body()).await;
        assert_eq!(batch["imported"], 3);
        assert_eq!(batch["total_in_cents"], 420_050);
        assert_eq!(batch["total_out_cents"], 5_250);
        assert_eq!(
            batch["category_totals"],
            json!({ "in:salary": 420_050, "out:eating": 4_250, "out:groceries": 1_000 })
        );
        assert_eq!(batch["can_revert"], true);

        let incomes = get(&app, "/api/incomes").await;
        assert_eq!(incomes["data"][0]["source"], "Example Employer");
        assert_eq!(incomes["data"][0]["category"], "Salary");
        assert_eq!(incomes["data"][0]["bank_category"], "salary");
        assert_eq!(incomes["data"][0]["currency"], "RON");
        assert_eq!(incomes["data"][0]["origin"], "bt");

        let expenses = get(&app, "/api/expenses?sort_by=amount&sort_order=asc").await;
        let categories: Vec<_> = expenses["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["category"].clone())
            .collect();
        assert_eq!(categories, vec![json!("Food"), json!("Food")]);
        assert_eq!(
            expenses["totals_by_currency"],
            json!([{ "currency": "RON", "total_cents": 5_250 }])
        );

        let batch_id = batch["id"].as_str().unwrap();
        let linked = count(&pool, &format!(
        "SELECT (SELECT COUNT(*) FROM incomes WHERE import_batch_id = '{batch_id}') + (SELECT COUNT(*) FROM expenses WHERE import_batch_id = '{batch_id}')"
    )).await;
        assert_eq!(linked, 3);
    }
);

db_test!(
    one_invalid_row_stores_nothing,
    |app: Router, pool: PgPool| async move {
        let mut body = import_body();
        body["rows"][2]["bank_category"] = json!("salary"); // an income category on money out
        let (status, error) = call(&app, Method::POST, "/api/imports", Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            error["error"],
            "Row 3: choose a valid category for this direction"
        );
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM import_batches").await, 0);
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM incomes").await, 0);
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM learned_categories").await,
            0
        );
    }
);

db_test!(
    the_same_bank_reference_is_never_imported_twice,
    |app: Router, pool: PgPool| async move {
        import(&app, import_body()).await;
        let (status, error) = call(&app, Method::POST, "/api/imports", Some(import_body())).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            error["error"],
            "A transaction of this statement is already in the app"
        );
        // the failed import left nothing behind: one batch, three rows
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM import_batches").await, 1);
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM expenses").await, 2);
    }
);

db_test!(
    malformed_requests_are_refused,
    |app: Router, _pool: PgPool| async move {
        let (status, _) = call(
            &app,
            Method::POST,
            "/api/imports",
            Some(json!({ "rows": [] })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let mut fractional = import_body();
        fractional["rows"][0]["amount_cents"] = json!(12.5);
        let (status, _) = call(&app, Method::POST, "/api/imports", Some(fractional)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let mut bad_direction = import_body();
        bad_direction["rows"][0]["direction"] = json!("sideways");
        let (status, _) = call(&app, Method::POST, "/api/imports", Some(bad_direction)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
);

db_test!(
    hostile_text_is_stored_as_data,
    |app: Router, pool: PgPool| async move {
        let mut body = import_body();
        body["rows"][1]["name"] = json!("x'); DROP TABLE expenses; --");
        import(&app, body).await;
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM expenses WHERE source LIKE 'x''); DROP%'"
            )
            .await,
            1
        );
    }
);

// ---------------------------------------------------------------- context and duplicates

db_test!(
    context_returns_learned_choices_and_deposits,
    |app: Router, _pool: PgPool| async move {
        assert_eq!(
            get(&app, "/api/imports/context").await,
            json!({ "learned": {}, "deposit_ledger": {} })
        );
        let mut body = import_body();
        body["deposits"] = json!([
            { "account": "DEPA0001", "kind": "open", "amount_cents": 100_000, "date": "2026-01-05" },
            { "account": "DEPB0002", "kind": "principal", "amount_cents": 200_000, "date": null }
        ]);
        import(&app, body).await;
        let context = get(&app, "/api/imports/context").await;
        assert_eq!(context["learned"], json!({ "out=EXAMPLE PIZZA": "eating" }));
        assert_eq!(
            context["deposit_ledger"]["DEPA0001"],
            json!({ "amount_cents": 100_000, "opened_on": "2026-01-05", "closed": false })
        );
        assert_eq!(context["deposit_ledger"]["DEPB0002"]["closed"], true);
    }
);

db_test!(
    a_maturity_closes_the_deposit_and_a_later_choice_overwrites_a_learned_one,
    |app: Router, _pool: PgPool| async move {
        let mut first = import_body();
        first["deposits"] = json!([{ "account": "DEPC0003", "kind": "open", "amount_cents": 300_000, "date": "2026-02-07" }]);
        import(&app, first).await;

        let second = json!({
            "file_name": "second.pdf", "rows_read": 1, "left_out": 0, "already_present": 0, "days_checked": 1, "days_mismatched": 0,
            "rows": [row("in", "2026-04-07", 12_000, "Deposit interest", "invest", "R-INT")],
            "learned": [{ "key": "out=EXAMPLE PIZZA", "direction": "out", "bank_category": "fun" }],
            "deposits": [{ "account": "DEPC0003", "kind": "close" }]
        });
        import(&app, second).await;
        let context = get(&app, "/api/imports/context").await;
        assert_eq!(context["deposit_ledger"]["DEPC0003"]["closed"], true);
        assert_eq!(context["learned"]["out=EXAMPLE PIZZA"], "fun");
    }
);

db_test!(
    duplicates_follow_the_guide_order,
    |app: Router, pool: PgPool| async move {
        import(&app, import_body()).await;
        // a hand-typed expense on another day
        let (status, manual) = call(&app, Method::POST, "/api/expenses", Some(json!({
        "amount_cents": 777, "source": "Typed by hand", "category": "Food", "description": null, "received_on": "2026-01-07"
    }))).await;
        assert_eq!(status, StatusCode::CREATED);

        let (status, result) = call(&app, Method::POST, "/api/imports/duplicates", Some(json!({ "rows": [
        { "direction": "out", "received_on": "2026-01-05", "amount_cents": 1_000, "name": "Example Market", "bank_ref": "R-1" },
        { "direction": "out", "received_on": "2026-01-06", "amount_cents": 4_250, "name": "EXAMPLE  PIZZA", "bank_ref": null },
        { "direction": "in", "received_on": "2026-01-10", "amount_cents": 420_050, "name": "New Employer Name", "bank_ref": "R-OTHER" },
        { "direction": "out", "received_on": "2026-01-07", "amount_cents": 777, "name": "Card shop", "bank_ref": "R-9" },
        { "direction": "out", "received_on": "2026-01-07", "amount_cents": 777, "name": "Card shop", "bank_ref": "R-10" },
        { "direction": "out", "received_on": "2026-01-08", "amount_cents": 1, "name": "New", "bank_ref": "R-NEW" }
    ] }))).await;
        assert_eq!(status, StatusCode::OK);
        let kinds: Vec<Value> = result["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["kind"].clone())
            .collect();
        assert_eq!(
            kinds,
            vec![
                json!("ref"),
                json!("same"),
                json!("renamed"),
                json!("manual"),
                Value::Null,
                Value::Null
            ]
        );
        assert_eq!(result["matches"][3]["record_id"], manual["id"]);
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM expenses").await,
            3,
            "matching never writes"
        );
    }
);

db_test!(
    a_renamed_entry_takes_the_statement_name_on_import,
    |app: Router, _pool: PgPool| async move {
        import(&app, import_body()).await;
        let income_id = get(&app, "/api/incomes").await["data"][0]["id"].clone();
        let body = json!({
            "file_name": "again.pdf", "rows_read": 2, "left_out": 0, "already_present": 1, "days_checked": 1, "days_mismatched": 0,
            "rows": [row("out", "2026-01-20", 500, "Other shop", "shopping", "R-NEW")],
            "renames": [{ "record_id": income_id, "direction": "in", "name": "Example Employer Ltd" }]
        });
        import(&app, body).await;
        assert_eq!(
            get(&app, "/api/incomes").await["data"][0]["source"],
            "Example Employer Ltd"
        );

        // a hand-typed entry is never renamed
        let (_, manual) = call(&app, Method::POST, "/api/incomes", Some(json!({
        "amount_cents": 100, "source": "Typed", "category": "Other", "description": null, "received_on": "2026-01-01"
    }))).await;
        let bad = json!({
            "file_name": "bad.pdf", "rows_read": 1, "left_out": 0, "already_present": 1, "days_checked": 0, "days_mismatched": 0,
            "rows": [row("out", "2026-01-21", 500, "Shop", "shopping", "R-NEWER")],
            "renames": [{ "record_id": manual["id"], "direction": "in", "name": "Hijacked" }]
        });
        let (status, _) = call(&app, Method::POST, "/api/imports", Some(bad)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (_, typed) = call(
            &app,
            Method::GET,
            &format!("/api/incomes/{}", manual["id"].as_str().unwrap()),
            None,
        )
        .await;
        assert_eq!(typed["source"], "Typed");
    }
);

// ---------------------------------------------------------------- bank rows are read-only

db_test!(
    imported_rows_can_be_recategorized_but_not_edited_or_deleted,
    |app: Router, _pool: PgPool| async move {
        import(&app, import_body()).await;
        let expense = get(&app, "/api/expenses?q=Example%20Market").await["data"][0].clone();
        let id = expense["id"].as_str().unwrap();

        let (status, error) = call(&app, Method::PUT, &format!("/api/expenses/{id}"), Some(json!({
        "amount_cents": 1, "source": "Changed", "category": "Food", "description": null, "received_on": "2026-01-05"
    }))).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            error["error"],
            "Imported bank entries can only be recategorized"
        );

        let (status, _) = call(&app, Method::DELETE, &format!("/api/expenses/{id}"), None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let (status, _) = call(
            &app,
            Method::DELETE,
            &format!("/api/expenses/{}", uuid::Uuid::new_v4()),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&app, Method::PUT, &format!("/api/expenses/{}", uuid::Uuid::new_v4()), Some(json!({
        "amount_cents": 1, "source": "Changed", "category": "Food", "description": null, "received_on": "2026-01-05"
    }))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(get(&app, &format!("/api/expenses/{id}")).await, expense);
    }
);

db_test!(
    recategorizing_changes_every_entry_with_the_same_name_and_learns,
    |app: Router, pool: PgPool| async move {
        let mut body = import_body();
        body["rows"] = json!([
            row(
                "out",
                "2026-01-05",
                1_000,
                "Example Market",
                "groceries",
                "R-1"
            ),
            row(
                "out",
                "2026-01-09",
                2_000,
                "example market",
                "groceries",
                "R-2"
            ),
            row(
                "out",
                "2026-01-09",
                3_000,
                "Another Shop",
                "groceries",
                "R-3"
            ),
        ]);
        import(&app, body).await;
        let id = get(&app, "/api/expenses?sort_by=amount&sort_order=asc").await["data"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let (status, result) = call(
            &app,
            Method::PATCH,
            &format!("/api/bank-entries/expenses/{id}/category"),
            Some(json!({
                "bank_category": "fun", "learned_key": "out=EXAMPLE MARKET"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(
            result,
            json!({ "updated": 2, "category": "Other", "bank_category": "fun" })
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM expenses WHERE bank_category = 'fun' AND category = 'Other'"
            )
            .await,
            2
        );
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM expenses WHERE source = 'Another Shop' AND bank_category = 'groceries'").await, 1);
        assert_eq!(
            get(&app, "/api/imports/context").await["learned"]["out=EXAMPLE MARKET"],
            "fun"
        );
    }
);

db_test!(
    recategorize_refuses_bad_requests,
    |app: Router, _pool: PgPool| async move {
        import(&app, import_body()).await;
        let id = get(&app, "/api/expenses").await["data"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let patch = |kind: &str, id: &str, cat: &str, key: &str| {
            (
                format!("/api/bank-entries/{kind}/{id}/category"),
                json!({ "bank_category": cat, "learned_key": key }),
            )
        };
        for (uri, body, expected) in [
            {
                let (u, b) = patch("expenses", &id, "salary", "out=X");
                (u, b, StatusCode::UNPROCESSABLE_ENTITY)
            },
            {
                let (u, b) = patch("expenses", &id, "fun", "in=X");
                (u, b, StatusCode::UNPROCESSABLE_ENTITY)
            },
            {
                let (u, b) = patch("budgets", &id, "fun", "out=X");
                (u, b, StatusCode::NOT_FOUND)
            },
            {
                let (u, b) = patch(
                    "expenses",
                    &uuid::Uuid::new_v4().to_string(),
                    "fun",
                    "out=X",
                );
                (u, b, StatusCode::NOT_FOUND)
            },
            {
                let (u, b) = patch("incomes", &id, "salary", "in=X");
                (u, b, StatusCode::NOT_FOUND)
            },
        ] {
            let (status, _) = call(&app, Method::PATCH, &uri, Some(body)).await;
            assert_eq!(status, expected, "{uri}");
        }
        let (_, manual) = call(&app, Method::POST, "/api/expenses", Some(json!({
        "amount_cents": 100, "source": "Typed", "category": "Food", "description": null, "received_on": "2026-01-01"
    }))).await;
        let (uri, body) = patch(
            "expenses",
            manual["id"].as_str().unwrap(),
            "fun",
            "out=TYPED",
        );
        let (status, _) = call(&app, Method::PATCH, &uri, Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
);

// ---------------------------------------------------------------- history and revert

db_test!(
    revert_removes_only_that_import_and_needs_the_word_revert,
    |app: Router, pool: PgPool| async move {
        let mut first = import_body();
        first["deposits"] = json!([{ "account": "DEPA0001", "kind": "open", "amount_cents": 100_000, "date": "2026-01-05" }]);
        let batch = import(&app, first).await;
        let other = json!({
            "file_name": "other.pdf", "rows_read": 1, "left_out": 0, "already_present": 0, "days_checked": 1, "days_mismatched": 0,
            "rows": [row("out", "2026-02-01", 900, "Kept Shop", "shopping", "R-KEEP")]
        });
        import(&app, other).await;
        call(&app, Method::POST, "/api/expenses", Some(json!({
        "amount_cents": 100, "source": "Typed", "category": "Food", "description": null, "received_on": "2026-01-05"
    }))).await;
        let id = batch["id"].as_str().unwrap();
        let uri = format!("/api/imports/{id}/revert");

        for word in ["revert", "", "REVERT "] {
            let (status, _) =
                call(&app, Method::POST, &uri, Some(json!({ "confirm": word }))).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{word:?}");
        }
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM incomes").await, 1);

        let (status, reverted) = call(
            &app,
            Method::POST,
            &uri,
            Some(json!({ "confirm": "REVERT" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reverted}");
        assert!(reverted["reverted_at"].is_string());
        assert_eq!(reverted["can_revert"], false);
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM incomes").await, 0);
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) FROM expenses WHERE source IN ('Kept Shop', 'Typed')"
            )
            .await,
            2
        );
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM expenses").await, 2);
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM deposit_ledger").await, 0);

        // the history keeps it, marked reverted; a second revert is refused
        let history = get(&app, "/api/imports").await;
        assert_eq!(history.as_array().unwrap().len(), 2);
        let (status, _) = call(
            &app,
            Method::POST,
            &uri,
            Some(json!({ "confirm": "REVERT" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        // and the same statement can be imported again
        import(&app, import_body()).await;
    }
);

db_test!(
    revert_reopens_deposits_the_import_closed,
    |app: Router, _pool: PgPool| async move {
        let mut first = import_body();
        first["deposits"] = json!([{ "account": "DEPC0003", "kind": "open", "amount_cents": 300_000, "date": "2026-02-07" }]);
        import(&app, first).await;
        let second = import(&app, json!({
        "file_name": "second.pdf", "rows_read": 1, "left_out": 0, "already_present": 0, "days_checked": 1, "days_mismatched": 0,
        "rows": [row("in", "2026-04-07", 12_000, "Deposit interest", "invest", "R-INT")],
        "deposits": [{ "account": "DEPC0003", "kind": "close" }]
    })).await;
        let (status, _) = call(
            &app,
            Method::POST,
            &format!("/api/imports/{}/revert", second["id"].as_str().unwrap()),
            Some(json!({ "confirm": "REVERT" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            get(&app, "/api/imports/context").await["deposit_ledger"]["DEPC0003"]["closed"],
            false
        );
    }
);

db_test!(
    revert_is_locked_after_30_days,
    |app: Router, pool: PgPool| async move {
        let batch = import(&app, import_body()).await;
        let id = batch["id"].as_str().unwrap();
        sqlx::query("UPDATE import_batches SET imported_at = NOW() - INTERVAL '31 days' WHERE id = $1::uuid")
        .bind(id).execute(&pool).await.unwrap();
        assert_eq!(get(&app, "/api/imports").await[0]["can_revert"], false);
        let (status, error) = call(
            &app,
            Method::POST,
            &format!("/api/imports/{id}/revert"),
            Some(json!({ "confirm": "REVERT" })),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            error["error"],
            "An import can only be reverted within 30 days"
        );
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM incomes").await, 1);
    }
);

db_test!(
    history_entries_are_removed_only_after_a_revert,
    |app: Router, pool: PgPool| async move {
        let batch = import(&app, import_body()).await;
        let id = batch["id"].as_str().unwrap();
        let (status, _) = call(&app, Method::DELETE, &format!("/api/imports/{id}"), None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        call(
            &app,
            Method::POST,
            &format!("/api/imports/{id}/revert"),
            Some(json!({ "confirm": "REVERT" })),
        )
        .await;
        let (status, _) = call(&app, Method::DELETE, &format!("/api/imports/{id}"), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM import_batches").await, 0);
        let (status, _) = call(&app, Method::DELETE, &format!("/api/imports/{id}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(
            &app,
            Method::POST,
            &format!("/api/imports/{id}/revert"),
            Some(json!({ "confirm": "REVERT" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
);

db_test!(
    history_lists_newest_first_with_revert_deadline,
    |app: Router, _pool: PgPool| async move {
        assert_eq!(get(&app, "/api/imports").await, json!([]));
        import(&app, import_body()).await;
        let history = get(&app, "/api/imports").await;
        let entry = &history[0];
        for field in [
            "id",
            "file_name",
            "imported_at",
            "period_from",
            "period_to",
            "rows_read",
            "imported",
            "left_out",
            "already_present",
            "total_in_cents",
            "total_out_cents",
            "days_checked",
            "days_mismatched",
            "category_totals",
            "reverted_at",
            "revert_deadline",
            "can_revert",
        ] {
            assert!(entry.get(field).is_some(), "missing {field}");
        }
        assert_eq!(entry["rows_read"], 4);
        assert_eq!(entry["left_out"], 1);
    }
);

// ---------------------------------------------------------------- regression for typed records

db_test!(
    typed_records_stay_usd_and_manual,
    |app: Router, _pool: PgPool| async move {
        let (status, created) = call(&app, Method::POST, "/api/incomes", Some(json!({
        "amount_cents": 1250, "source": "Consulting", "category": "Freelance", "description": null, "received_on": "2026-05-01"
    }))).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["currency"], "USD");
        assert_eq!(created["origin"], "manual");
        assert_eq!(created["bank_category"], Value::Null);
        import(&app, import_body()).await;
        let list = get(&app, "/api/incomes").await;
        assert_eq!(list["total_amount_cents"], 1250 + 420_050);
        assert_eq!(
            list["totals_by_currency"],
            json!([
                { "currency": "RON", "total_cents": 420_050 },
                { "currency": "USD", "total_cents": 1250 }
            ])
        );
        let filtered = get(&app, "/api/incomes?category=Freelance").await;
        assert_eq!(
            filtered["totals_by_currency"],
            json!([{ "currency": "USD", "total_cents": 1250 }])
        );
    }
);

db_test!(
    migrations_are_idempotent_with_imports,
    |app: Router, pool: PgPool| async move {
        import(&app, import_body()).await;
        crate::db::migrate(&pool).await.unwrap();
        crate::db::migrate(&pool).await.unwrap();
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM import_batches").await, 1);
        assert_eq!(
            count(&pool, "SELECT COUNT(*) FROM expenses WHERE origin = 'bt'").await,
            2
        );
    }
);
