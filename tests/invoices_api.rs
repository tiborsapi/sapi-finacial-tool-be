//! API integration tests for `/api/invoices` (MT-01, MT-02 in the feature plan).
//!
//! Each test gets its own freshly migrated database from `#[sqlx::test]`, so
//! the tests are isolated and run in parallel. They need `DATABASE_URL` to
//! point at a PostgreSQL server where the user may create databases, e.g.
//! `postgres://finance:finance_dev_password@localhost:5433/finance_db`.
//!
//! Dates are relative to today with several days of margin, so the overdue
//! assertions hold whatever day the tests run on.

mod common;

use axum::http::StatusCode;
use common::{day, invoice, with, Api};
use serde_json::{json, Value};
use sqlx::PgPool;

fn invoice_numbers(list: &Value) -> Vec<&str> {
    list["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|invoice| invoice["invoice_number"].as_str().unwrap())
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn creates_reads_and_deletes_an_invoice(pool: PgPool) {
    let api = Api::new(pool);

    let (status, created) = api.post("/api/invoices", invoice("INV-1")).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["invoice_number"], "INV-1");
    assert_eq!(created["direction"], "issued");
    assert_eq!(created["partner_name"], "Acme Kft.");
    assert_eq!(created["amount_cents"], 150_000);
    assert_eq!(created["issue_date"], day(-5));
    assert_eq!(created["due_date"], day(10));
    assert_eq!(created["status"], "open");
    assert_eq!(created["paid_on"], Value::Null);
    assert_eq!(created["description"], "Website maintenance");
    assert_eq!(created["income_id"], Value::Null);
    assert_eq!(created["is_overdue"], false);

    let uri = format!("/api/invoices/{}", created["id"].as_str().unwrap());
    let (status, fetched) = api.get(&uri).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched, created);

    assert_eq!(api.delete(&uri).await, StatusCode::NO_CONTENT);
    let (status, body) = api.get(&uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "Invoice not found" }));
    assert_eq!(api.delete(&uri).await, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn rejects_duplicate_invoice_numbers_ignoring_case(pool: PgPool) {
    let api = Api::new(pool);
    api.create(invoice("INV-1")).await;
    let second = api.create(invoice("INV-2")).await;
    let conflict = json!({ "error": "An invoice with this number already exists" });

    let (status, body) = api.post("/api/invoices", invoice("inv-1")).await;
    assert_eq!((status, body), (StatusCode::CONFLICT, conflict.clone()));

    let (status, body) = api
        .put(&format!("/api/invoices/{second}"), invoice("INV-1"))
        .await;
    assert_eq!((status, body), (StatusCode::CONFLICT, conflict));
}

#[sqlx::test(migrations = "./migrations")]
async fn updates_every_field_of_an_invoice(pool: PgPool) {
    let api = Api::new(pool);
    let id = api.create(invoice("INV-1")).await;

    let changed = json!({
        "invoice_number": "INV-1-B",
        "direction": "received",
        "partner_name": "Utility Co.",
        "amount_cents": 4_200,
        "issue_date": day(-20),
        "due_date": day(-10),
        "description": null
    });
    let (status, updated) = api.put(&format!("/api/invoices/{id}"), changed).await;

    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["invoice_number"], "INV-1-B");
    assert_eq!(updated["direction"], "received");
    assert_eq!(updated["partner_name"], "Utility Co.");
    assert_eq!(updated["amount_cents"], 4_200);
    assert_eq!(updated["issue_date"], day(-20));
    assert_eq!(updated["due_date"], day(-10));
    assert_eq!(updated["description"], Value::Null);
    assert_eq!(updated["is_overdue"], true);
    assert_ne!(updated["updated_at"], updated["created_at"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn enforces_status_transitions(pool: PgPool) {
    let api = Api::new(pool);
    let id = api.create(invoice("INV-1")).await;
    let uri = format!("/api/invoices/{id}");
    let paid = with(
        invoice("INV-1"),
        json!({ "status": "paid", "paid_on": day(0) }),
    );

    let (status, body) = api.put(&uri, paid.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["status"], &body["paid_on"]),
        (&json!("paid"), &json!(day(0)))
    );

    for (next, message) in [
        (invoice("INV-1"), "A paid invoice cannot be changed to open"),
        (
            with(invoice("INV-1"), json!({ "status": "cancelled" })),
            "A paid invoice cannot be changed to cancelled",
        ),
    ] {
        let (status, body) = api.put(&uri, next).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"], message);
    }

    let corrected = with(paid, json!({ "partner_name": "Acme Zrt." }));
    let (status, body) = api.put(&uri, corrected).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["status"], &body["partner_name"]),
        (&json!("paid"), &json!("Acme Zrt."))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn cancelled_invoices_cannot_be_reopened_or_paid(pool: PgPool) {
    let api = Api::new(pool);
    let cancelled = with(invoice("INV-1"), json!({ "status": "cancelled" }));
    let uri = format!("/api/invoices/{}", api.create(cancelled).await);

    for next in [
        invoice("INV-1"),
        with(
            invoice("INV-1"),
            json!({ "status": "paid", "paid_on": day(0) }),
        ),
    ] {
        let (status, _) = api.put(&uri, next).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let (_, stored) = api.get(&uri).await;
    assert_eq!(stored["status"], "cancelled");
}

#[sqlx::test(migrations = "./migrations")]
async fn updating_a_missing_invoice_returns_not_found(pool: PgPool) {
    let api = Api::new(pool);
    let (status, body) = api
        .put(
            "/api/invoices/00000000-0000-0000-0000-000000000001",
            invoice("INV-1"),
        )
        .await;
    assert_eq!(
        (status, body),
        (
            StatusCode::NOT_FOUND,
            json!({ "error": "Invoice not found" })
        )
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn links_an_issued_invoice_to_an_income(pool: PgPool) {
    let api = Api::new(pool);
    let (status, income) = api
        .post(
            "/api/incomes",
            json!({
                "amount_cents": 150_000,
                "source": "Acme Kft.",
                "category": "Business",
                "received_on": day(0)
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let income_id = income["id"].as_str().unwrap();

    let (status, body) = api
        .post(
            "/api/invoices",
            with(
                invoice("INV-MISSING"),
                json!({ "income_id": "00000000-0000-0000-0000-000000000001" }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "The linked income does not exist");

    let linked = with(invoice("INV-1"), json!({ "income_id": income_id }));
    let uri = format!("/api/invoices/{}", api.create(linked).await);
    let (_, stored) = api.get(&uri).await;
    assert_eq!(stored["income_id"], income_id);

    assert_eq!(
        api.delete(&format!("/api/incomes/{income_id}")).await,
        StatusCode::NO_CONTENT
    );
    let (status, stored) = api.get(&uri).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stored["income_id"], Value::Null);
}

#[sqlx::test(migrations = "./migrations")]
async fn reports_overdue_invoices_and_open_totals(pool: PgPool) {
    let api = Api::new(pool);
    let past_due = json!({ "issue_date": day(-30), "due_date": day(-10) });
    api.create(with(invoice("OVERDUE"), past_due.clone())).await;
    api.create(with(invoice("FUTURE"), json!({ "amount_cents": 2_000 })))
        .await;
    api.create(with(
        invoice("PAID"),
        with(
            past_due.clone(),
            json!({ "status": "paid", "paid_on": day(-1) }),
        ),
    ))
    .await;
    api.create(with(
        invoice("CANCELLED"),
        with(past_due, json!({ "status": "cancelled" })),
    ))
    .await;

    let all = api.list("sort_by=invoice_number").await;
    let overdue_flags: Vec<(&str, bool)> = all["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|invoice| {
            (
                invoice["invoice_number"].as_str().unwrap(),
                invoice["is_overdue"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        overdue_flags,
        [
            ("CANCELLED", false),
            ("FUTURE", false),
            ("OVERDUE", true),
            ("PAID", false)
        ]
    );
    assert_eq!(all["open_amount_cents"], 152_000);
    assert_eq!(all["overdue_amount_cents"], 150_000);

    let overdue = api.list("overdue=true").await;
    assert_eq!(invoice_numbers(&overdue), ["OVERDUE"]);
    assert_eq!(overdue["open_amount_cents"], 150_000);
}

#[sqlx::test(migrations = "./migrations")]
async fn filters_by_search_direction_status_and_issue_date(pool: PgPool) {
    let api = Api::new(pool);
    api.create(with(
        invoice("INV-ACME"),
        json!({ "issue_date": day(-40), "due_date": day(-40) }),
    ))
    .await;
    api.create(with(
        invoice("INV-2"),
        json!({ "partner_name": "Globex", "direction": "received" }),
    ))
    .await;
    api.create(with(
        invoice("INV-3"),
        json!({ "partner_name": "ACME Holding", "status": "cancelled" }),
    ))
    .await;

    let cases: [(String, Vec<&str>); 9] = [
        ("q=acme".into(), vec!["INV-3", "INV-ACME"]),
        ("q=%20inv-2%20".into(), vec!["INV-2"]),
        ("direction=received".into(), vec!["INV-2"]),
        ("status=cancelled".into(), vec!["INV-3"]),
        (
            "direction=&status=".into(),
            vec!["INV-2", "INV-3", "INV-ACME"],
        ),
        (format!("from={}", day(-10)), vec!["INV-2", "INV-3"]),
        (format!("to={}", day(-10)), vec!["INV-ACME"]),
        ("q=acme&status=open".into(), vec!["INV-ACME"]),
        ("q=nothing-matches".into(), vec![]),
    ];
    for (query, expected) in cases {
        let list = api.list(&format!("{query}&sort_by=invoice_number")).await;
        assert_eq!(invoice_numbers(&list), expected, "{query}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn paginates_and_sorts_with_totals_across_all_pages(pool: PgPool) {
    let api = Api::new(pool);
    for (number, amount) in [("INV-A", 300), ("INV-B", 100), ("INV-C", 200)] {
        api.create(with(invoice(number), json!({ "amount_cents": amount })))
            .await;
    }

    let first = api
        .list("per_page=2&page=1&sort_by=amount_cents&sort_order=desc")
        .await;
    assert_eq!(invoice_numbers(&first), ["INV-A", "INV-C"]);
    assert_eq!(
        first["pagination"],
        json!({ "page": 1, "per_page": 2, "total_items": 3, "total_pages": 2 })
    );
    assert_eq!(first["open_amount_cents"], 600);

    let second = api
        .list("per_page=2&page=2&sort_by=amount_cents&sort_order=desc")
        .await;
    assert_eq!(invoice_numbers(&second), ["INV-B"]);

    let ascending = api.list("sort_by=amount_cents&sort_order=asc").await;
    assert_eq!(invoice_numbers(&ascending), ["INV-B", "INV-C", "INV-A"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn answers_invalid_requests_with_a_json_error(pool: PgPool) {
    let api = Api::new(pool);

    let (status, body) = api
        .post(
            "/api/invoices",
            with(invoice("INV-1"), json!({ "due_date": day(-30) })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body,
        json!({ "error": "The due date must be on or after the issue date" })
    );

    let (status, body) = api.get("/api/invoices?sort_by=created_at").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().starts_with("Sort by"));

    let empty = api.list("").await;
    assert_eq!(empty["data"], json!([]));
    assert_eq!(empty["pagination"]["total_pages"], 0);
}
