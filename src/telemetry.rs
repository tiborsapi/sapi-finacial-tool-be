//! Request tracing (TAR-05).
//!
//! Every HTTP request is one trace: a server span for the request and, inside
//! it, a span for each step the request goes through (handler, validation,
//! SQL statements). Each span records when it started and how long it took,
//! so a trace shows the whole flow of a request and where its time went.
//!
//! When `OTEL_EXPORTER_OTLP_ENDPOINT` is set, the spans are exported over
//! OTLP/HTTP; the Compose stack sends them to Jaeger. Without it no trace is
//! recorded and the spans only add context to the log lines.

use anyhow::Result;
use axum::{
    extract::{MatchedPath, Request},
    http::{HeaderMap, HeaderValue, Response},
    middleware::Next,
    response::IntoResponse,
};
use opentelemetry::{
    propagation::{Extractor, TextMapPropagator},
    trace::{TraceContextExt, TraceId, TracerProvider},
    Context,
};
use opentelemetry_sdk::{propagation::TraceContextPropagator, trace::SdkTracerProvider, Resource};
use std::{io::IsTerminal, time::Duration};
use tracing::{field::Empty, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

/// The service name the traces are recorded under.
pub const SERVICE_NAME: &str = "finance-management-backend";

/// Response header carrying the id of the request's trace, so a client (or a
/// test) can look the trace up.
pub const TRACE_ID_HEADER: &str = "x-trace-id";

/// The environment variable that turns trace export on.
const OTLP_ENDPOINT_VARIABLE: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// Keeps the trace exporter running; [`Telemetry::shutdown`] flushes it.
pub struct Telemetry {
    provider: Option<SdkTracerProvider>,
}

impl Telemetry {
    /// Exports the spans still buffered. Call it before the process exits.
    pub fn shutdown(self) {
        if let Some(provider) = self.provider {
            if let Err(error) = provider.shutdown() {
                tracing::warn!(%error, "Could not flush the remaining traces");
            }
        }
    }
}

/// Installs the global subscriber: log lines filtered by `RUST_LOG` (default
/// `info`) and, when an OTLP endpoint is configured, trace export.
pub fn init() -> Result<Telemetry> {
    let provider = match std::env::var(OTLP_ENDPOINT_VARIABLE) {
        Ok(_) => Some(otlp_provider()?),
        Err(_) => None,
    };
    let traces = provider
        .as_ref()
        .map(|provider| tracing_opentelemetry::layer().with_tracer(provider.tracer(SERVICE_NAME)));

    tracing_subscriber::registry()
        .with(EnvFilter::new(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_owned()),
        ))
        // Colors only on a terminal: in container logs they would split
        // `key=value` pairs with escape codes.
        .with(tracing_subscriber::fmt::layer().with_ansi(std::io::stdout().is_terminal()))
        .with(traces)
        .init();

    Ok(Telemetry { provider })
}

/// A tracer provider that batches spans and sends them to the endpoint in
/// `OTEL_EXPORTER_OTLP_ENDPOINT`.
fn otlp_provider() -> Result<SdkTracerProvider> {
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .build()?;
    Ok(SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(Resource::builder().with_service_name(SERVICE_NAME).build())
        .build())
}

/// Reads a W3C `traceparent` header, so a request sent from a traced caller
/// joins the caller's trace. Returns an empty context if there is no valid one.
pub fn parent_context(headers: &HeaderMap) -> Context {
    TraceContextPropagator::new().extract(&Headers(headers))
}

struct Headers<'a>(&'a HeaderMap);

impl Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|value| value.to_str().ok())
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(|name| name.as_str()).collect()
    }
}

/// The server span of a request, named `METHOD /route` after the matched
/// route, so requests to different invoices group under one name. The query
/// string is left out: it can contain the search text.
pub fn request_span<B>(request: &Request<B>) -> Span {
    let method = request.method().as_str();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched route", MatchedPath::as_str);

    let span = tracing::info_span!(
        "http_request",
        otel.name = format!("{method} {route}"),
        otel.kind = "server",
        otel.status_code = Empty,
        http.request.method = method,
        http.route = route,
        url.path = request.uri().path(),
        http.response.status_code = Empty,
        trace_id = Empty,
    );
    // Fails only when no OpenTelemetry layer is installed; the span then has
    // no trace to join, which is fine.
    let _ = span.set_parent(parent_context(request.headers()));
    span
}

/// Records the response status on the server span; server errors mark the
/// span as failed.
pub fn record_response<B>(response: &Response<B>, _latency: Duration, span: &Span) {
    let status = response.status();
    span.record("http.response.status_code", status.as_u16());
    if status.is_server_error() {
        span.record("otel.status_code", "ERROR");
    }
}

/// Middleware inside the server span: records the trace id on the span (so
/// every log line of the request carries it) and returns it in the
/// [`TRACE_ID_HEADER`] response header.
pub async fn expose_trace_id(request: Request, next: Next) -> impl IntoResponse {
    let span = Span::current();
    let trace_id = span.context().span().span_context().trace_id();
    if trace_id == TraceId::INVALID {
        return next.run(request).await;
    }

    let trace_id = trace_id.to_string();
    span.record("trace_id", tracing::field::display(&trace_id));
    let mut response = next.run(request).await;
    if let Ok(value) = HeaderValue::from_str(&trace_id) {
        response.headers_mut().insert(TRACE_ID_HEADER, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry::trace::{SpanId, Status};
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SpanData};

    /// Runs `f` with spans exported to memory and returns the finished spans.
    fn recorded(f: impl FnOnce()) -> Vec<SpanData> {
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("tests")));
        tracing::subscriber::with_default(subscriber, f);
        provider.force_flush().unwrap();
        exporter.get_finished_spans().unwrap()
    }

    fn get(uri: &str) -> Request<()> {
        Request::get(uri).body(()).unwrap()
    }

    fn headers(traceparent: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("traceparent", HeaderValue::from_str(traceparent).unwrap());
        headers
    }

    #[test]
    fn reads_the_callers_trace_from_traceparent() {
        let context = parent_context(&headers(
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        ));
        let span = context.span();
        let parent = span.span_context();

        assert!(parent.is_remote());
        assert_eq!(
            parent.trace_id(),
            TraceId::from_hex("4bf92f3577b34da6a3ce929d0e0e4736").unwrap()
        );
        assert_eq!(
            parent.span_id(),
            SpanId::from_hex("00f067aa0ba902b7").unwrap()
        );
    }

    #[test]
    fn ignores_a_missing_or_malformed_traceparent() {
        for headers in [
            HeaderMap::new(),
            headers("not a traceparent"),
            headers("00-00000000000000000000000000000000-00f067aa0ba902b7-01"),
        ] {
            assert!(!parent_context(&headers).span().span_context().is_valid());
        }
    }

    #[test]
    fn names_a_request_outside_every_route_as_unmatched() {
        let spans = recorded(|| drop(request_span(&get("/nowhere?q=secret"))));

        assert_eq!(spans[0].name, "GET unmatched route");
    }

    #[test]
    fn marks_only_server_errors_as_failed() {
        for (status, failed) in [(200, false), (404, false), (422, false), (500, true)] {
            let spans = recorded(|| {
                let span = request_span(&get("/"));
                let response = Response::builder().status(status).body(()).unwrap();
                record_response(&response, Duration::ZERO, &span);
            });

            assert_eq!(
                matches!(spans[0].status, Status::Error { .. }),
                failed,
                "status {status}"
            );
        }
    }
}
