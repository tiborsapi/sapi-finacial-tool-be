//! Helpers shared by the API test binaries: an in-process client for the
//! application and builders for request bodies.
//!
//! Every test binary compiles this module but uses only part of it.
#![allow(dead_code)]

use axum::{
    body::{to_bytes, Body},
    http::{Method, Request, Response, StatusCode},
    Router,
};
use chrono::{Days, NaiveDate, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;

pub struct Api {
    app: Router,
}

impl Api {
    pub fn new(pool: PgPool) -> Self {
        Self {
            app: finance_management_backend::app(pool),
        }
    }

    /// Sends a request as it is and returns the whole response.
    pub async fn request(&self, request: Request<Body>) -> Response<Body> {
        self.app.clone().oneshot(request).await.unwrap()
    }

    pub async fn send(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder().method(method).uri(uri);
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();

        let response = self.request(request).await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, json)
    }

    pub async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.send(Method::GET, uri, None).await
    }

    pub async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::POST, uri, Some(body)).await
    }

    pub async fn put(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::PUT, uri, Some(body)).await
    }

    pub async fn delete(&self, uri: &str) -> StatusCode {
        self.send(Method::DELETE, uri, None).await.0
    }

    /// Creates an invoice and returns its id.
    pub async fn create(&self, body: Value) -> String {
        let (status, invoice) = self.post("/api/invoices", body).await;
        assert_eq!(status, StatusCode::CREATED, "{invoice}");
        invoice["id"].as_str().unwrap().to_owned()
    }

    pub async fn list(&self, query: &str) -> Value {
        let (status, list) = self.get(&format!("/api/invoices?{query}")).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        list
    }
}

/// A date `offset` days from today, as the API formats it.
pub fn day(offset: i64) -> String {
    let today = Utc::now().date_naive();
    let date: NaiveDate = if offset >= 0 {
        today + Days::new(offset.unsigned_abs())
    } else {
        today - Days::new(offset.unsigned_abs())
    };
    date.to_string()
}

/// A valid open, issued invoice that is not overdue.
pub fn invoice(number: &str) -> Value {
    json!({
        "invoice_number": number,
        "direction": "issued",
        "partner_name": "Acme Kft.",
        "amount_cents": 150_000,
        "issue_date": day(-5),
        "due_date": day(10),
        "description": "Website maintenance"
    })
}

pub fn with(mut body: Value, changes: Value) -> Value {
    for (key, value) in changes.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}
