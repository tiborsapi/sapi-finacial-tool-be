//! Request tracing of the invoice API (TAR-05): every request is one trace,
//! with a span for each step it goes through and how long that step took.
//!
//! The spans go to an in-memory exporter instead of Jaeger. Like
//! `invoices_audit.rs`, this is its own test binary, because each test
//! installs its own `tracing` subscriber.

mod common;

use axum::{
    body::{to_bytes, Body},
    http::{header::CONTENT_TYPE, Method, Request, StatusCode},
};
use common::{day, invoice, with, Api};
use finance_management_backend::telemetry::TRACE_ID_HEADER;
use opentelemetry::trace::{SpanId, SpanKind, Status, TraceId, TracerProvider};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};
use serde_json::{json, Value};
use sqlx::PgPool;
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::{layer::SubscriberExt, Registry};

/// Records the spans of this test thread in memory.
struct Traces {
    exporter: InMemorySpanExporter,
    provider: SdkTracerProvider,
    _subscriber: DefaultGuard,
}

impl Traces {
    fn record() -> Self {
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        let layer = tracing_opentelemetry::layer().with_tracer(provider.tracer("tests"));
        Self {
            exporter,
            provider,
            _subscriber: tracing::subscriber::set_default(Registry::default().with(layer)),
        }
    }

    /// The finished spans of the trace whose server span is named `name`.
    fn trace(&self, name: &str) -> Trace {
        self.provider.force_flush().unwrap();
        let spans = self.exporter.get_finished_spans().unwrap();
        let server = spans
            .iter()
            .find(|span| span.name == name)
            .unwrap_or_else(|| panic!("no span named {name:?} in {:?}", names(&spans)))
            .clone();
        let trace_id = server.span_context.trace_id();
        Trace {
            spans: spans
                .into_iter()
                .filter(|span| span.span_context.trace_id() == trace_id)
                .collect(),
            server,
        }
    }
}

/// The spans of one request.
struct Trace {
    server: SpanData,
    spans: Vec<SpanData>,
}

impl Trace {
    fn span(&self, name: &str) -> &SpanData {
        self.spans
            .iter()
            .find(|span| span.name == name)
            .unwrap_or_else(|| panic!("no span named {name:?} in {:?}", names(&self.spans)))
    }

    /// The names of the direct children of the span `name`, in start order.
    fn steps_of(&self, name: &str) -> Vec<&str> {
        let parent = self.span(name).span_context.span_id();
        let mut children: Vec<&SpanData> = self
            .spans
            .iter()
            .filter(|span| span.parent_span_id == parent)
            .collect();
        children.sort_by_key(|span| span.start_time);
        children.iter().map(|span| span.name.as_ref()).collect()
    }

    fn trace_id(&self) -> String {
        self.server.span_context.trace_id().to_string()
    }
}

fn names(spans: &[SpanData]) -> Vec<&str> {
    spans.iter().map(|span| span.name.as_ref()).collect()
}

fn attribute(span: &SpanData, key: &str) -> Option<String> {
    span.attributes
        .iter()
        .find(|attribute| attribute.key.as_str() == key)
        .map(|attribute| attribute.value.to_string())
}

fn request(method: Method, uri: &str, body: Option<Value>) -> Request<Body> {
    let request = Request::builder().method(method).uri(uri);
    match body {
        Some(body) => request
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap()
}

/// What a test needs from a response.
struct Sent {
    status: StatusCode,
    trace_id: Option<String>,
}

/// Sends the request and reads the response body to its end: the request
/// span ends only with the body.
async fn send(api: &Api, request: Request<Body>) -> Sent {
    let response = api.request(request).await;
    let status = response.status();
    let trace_id = response
        .headers()
        .get(TRACE_ID_HEADER)
        .map(|value| value.to_str().unwrap().to_owned());
    to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Sent { status, trace_id }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_create_request_is_one_trace_with_a_span_per_step(pool: PgPool) {
    let traces = Traces::record();
    let api = Api::new(pool);

    let response = send(
        &api,
        request(Method::POST, "/api/invoices", Some(invoice("INV-1"))),
    )
    .await;

    assert_eq!(response.status, StatusCode::CREATED);
    let trace = traces.trace("POST /api/invoices");
    assert_eq!(
        response.trace_id.as_deref(),
        Some(trace.trace_id().as_str())
    );
    assert_eq!(trace.server.span_kind, SpanKind::Server);
    assert_eq!(trace.server.parent_span_id, SpanId::INVALID);
    assert_eq!(
        attribute(&trace.server, "http.route").unwrap(),
        "/api/invoices"
    );
    assert_eq!(
        attribute(&trace.server, "http.response.status_code").unwrap(),
        "201"
    );

    assert_eq!(trace.steps_of("POST /api/invoices"), ["invoices.create"]);
    assert_eq!(
        trace.steps_of("invoices.create"),
        ["invoices.validate_input", "INSERT invoices"]
    );
    let insert = trace.span("INSERT invoices");
    assert_eq!(insert.span_kind, SpanKind::Client);
    assert_eq!(attribute(insert, "db.system.name").unwrap(), "postgresql");
    assert_eq!(attribute(insert, "db.operation.name").unwrap(), "INSERT");

    for span in &trace.spans {
        assert!(
            span.end_time >= span.start_time,
            "{} has no duration",
            span.name
        );
        for attribute in &span.attributes {
            let value = attribute.value.to_string();
            assert!(
                !value.contains("Acme") && !value.contains("150000"),
                "{} leaks invoice data in {}",
                span.name,
                attribute.key
            );
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn an_update_traces_every_statement_of_its_transaction(pool: PgPool) {
    let traces = Traces::record();
    let api = Api::new(pool);
    let id = api.create(invoice("INV-1")).await;
    let paid = with(
        invoice("INV-1"),
        json!({ "status": "paid", "paid_on": day(0) }),
    );

    let response = send(
        &api,
        request(Method::PUT, &format!("/api/invoices/{id}"), Some(paid)),
    )
    .await;

    assert_eq!(response.status, StatusCode::OK);
    let trace = traces.trace("PUT /api/invoices/:id");
    assert_eq!(
        attribute(&trace.server, "url.path").unwrap(),
        format!("/api/invoices/{id}")
    );
    assert_eq!(
        attribute(trace.span("invoices.update"), "invoice.id").unwrap(),
        id
    );
    assert_eq!(
        trace.steps_of("invoices.update"),
        [
            "invoices.validate_input",
            "BEGIN",
            "SELECT invoices (for update)",
            "UPDATE invoices",
            "COMMIT"
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_list_request_times_the_totals_and_the_page_query(pool: PgPool) {
    let traces = Traces::record();
    let api = Api::new(pool);

    let response = send(
        &api,
        request(Method::GET, "/api/invoices?q=Acme&overdue=true", None),
    )
    .await;

    assert_eq!(response.status, StatusCode::OK);
    let trace = traces.trace("GET /api/invoices");
    // The query string can hold the search text, so it is not recorded.
    assert_eq!(
        attribute(&trace.server, "url.path").unwrap(),
        "/api/invoices"
    );
    assert_eq!(
        trace.steps_of("invoices.list"),
        [
            "invoices.validate_filters",
            "SELECT invoices (totals)",
            "SELECT invoices (page)"
        ]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_rejected_request_ends_after_validation(pool: PgPool) {
    let traces = Traces::record();
    let api = Api::new(pool);
    let invalid = with(invoice("INV-1"), json!({ "amount_cents": 0 }));

    let response = send(&api, request(Method::POST, "/api/invoices", Some(invalid))).await;

    assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
    let trace = traces.trace("POST /api/invoices");
    assert_eq!(
        attribute(&trace.server, "http.response.status_code").unwrap(),
        "422"
    );
    // A client error is not a failure of the server.
    assert_eq!(trace.server.status, Status::Unset);
    assert_eq!(
        trace.steps_of("invoices.create"),
        ["invoices.validate_input"]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn joins_the_trace_of_a_traced_caller(pool: PgPool) {
    let traces = Traces::record();
    let api = Api::new(pool);
    let mut call = request(Method::GET, "/api/invoices", None);
    call.headers_mut().insert(
        "traceparent",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
            .parse()
            .unwrap(),
    );

    let response = send(&api, call).await;

    let trace = traces.trace("GET /api/invoices");
    assert_eq!(
        trace.server.span_context.trace_id(),
        TraceId::from_hex("4bf92f3577b34da6a3ce929d0e0e4736").unwrap()
    );
    assert_eq!(
        trace.server.parent_span_id,
        SpanId::from_hex("00f067aa0ba902b7").unwrap()
    );
    assert_eq!(
        response.trace_id.as_deref(),
        Some("4bf92f3577b34da6a3ce929d0e0e4736")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn returns_no_trace_id_when_tracing_is_off(pool: PgPool) {
    let _subscriber = tracing::subscriber::set_default(Registry::default());
    let api = Api::new(pool);

    let response = send(&api, request(Method::GET, "/api/invoices", None)).await;

    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.trace_id.as_deref(), None);
}
