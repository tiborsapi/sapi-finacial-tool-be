//! Audit trail of the invoice API (TAR-05).
//!
//! This test lives in its own binary: `tracing` caches per call site whether a
//! subscriber is interested, and tests running in parallel in one process
//! would make that cache, and so this test, nondeterministic.

mod common;

use axum::http::StatusCode;
use common::{day, invoice, with, Api};
use serde_json::json;
use sqlx::PgPool;
use std::{
    fmt::Debug,
    sync::{Arc, Mutex},
};
use tracing::{
    field::{Field, Visit},
    Event, Subscriber,
};
use tracing_subscriber::{
    layer::{Context, SubscriberExt},
    Layer, Registry,
};

/// Records the message of every log event, to check the audit trail.
#[derive(Clone, Default)]
struct AuditLog(Arc<Mutex<Vec<String>>>);

impl AuditLog {
    fn invoice_events(&self) -> Vec<String> {
        let events = self.0.lock().unwrap();
        events
            .iter()
            .filter(|message| message.starts_with("invoice_"))
            .cloned()
            .collect()
    }
}

impl<S: Subscriber> Layer<S> for AuditLog {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        struct Message(Option<String>);
        impl Visit for Message {
            fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
                if field.name() == "message" {
                    self.0 = Some(format!("{value:?}"));
                }
            }
        }

        let mut message = Message(None);
        event.record(&mut message);
        if let Some(message) = message.0 {
            self.0.lock().unwrap().push(message);
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn logs_an_audit_event_for_every_change(pool: PgPool) {
    let audit = AuditLog::default();
    let _guard = tracing::subscriber::set_default(Registry::default().with(audit.clone()));
    let api = Api::new(pool);

    let uri = format!("/api/invoices/{}", api.create(invoice("INV-1")).await);
    let paid = with(
        invoice("INV-1"),
        json!({ "status": "paid", "paid_on": day(0) }),
    );
    assert_eq!(api.put(&uri, paid.clone()).await.0, StatusCode::OK);
    let corrected = with(paid, json!({ "partner_name": "Acme Zrt." }));
    assert_eq!(api.put(&uri, corrected).await.0, StatusCode::OK);
    assert_eq!(api.delete(&uri).await, StatusCode::NO_CONTENT);

    assert_eq!(
        audit.invoice_events(),
        [
            "invoice_created",
            "invoice_updated",
            "invoice_status_changed",
            "invoice_updated",
            "invoice_deleted",
        ]
    );
}
