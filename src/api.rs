use std::convert::Infallible;
use std::time::Instant;

use axum::extract::{DefaultBodyLimit, Query as Params, State};
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SentEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use logseam_engine::{Answer, Event, Facet, LEVELS, Query, QueryError, Request, Value, facets, search};
use serde::Deserialize;
use serde_json::{Map, Value as JsonValue, json};
use tokio::task::spawn_blocking;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged;
use tokio_stream::{Stream, StreamExt};

use crate::state::App;
use crate::{assets, ingest};

const MAX_BODY: usize = 16 * 1024 * 1024;
const MAX_EVENTS: usize = 1000;

/// So many refused lines are explained. The rest are only counted.
const EXPLAINED: usize = 10;

pub fn app(app: App) -> Router {
    Router::new()
        .route("/health", get(async || Json(json!({ "status": "ok" }))))
        .route("/api/events", post(add_events).layer(DefaultBodyLimit::max(MAX_BODY)))
        .route("/api/search", get(find))
        .route("/api/fields", get(fields))
        .route("/api/live", get(live))
        .route("/api/stats", get(stats))
        .with_state(app)
        .merge(assets::routes())
}

/// What went wrong, as Problem Details (RFC 9457).
struct Problem(StatusCode, JsonValue);

impl Problem {
    fn new(status: StatusCode, detail: impl ToString) -> Self {
        Self(status, json!({ "detail": detail.to_string() }))
    }

    /// Says where in the query the problem is, counted the way JavaScript counts letters.
    fn in_query(query: &str, problem: &QueryError) -> Self {
        let letters = |end: usize| query[..end].encode_utf16().count();
        let span = &problem.span;
        Self(
            StatusCode::BAD_REQUEST,
            json!({ "detail": problem.message, "start": letters(span.start), "end": letters(span.end) }),
        )
    }

    /// The reason is for the operator, not for whoever sent the request.
    fn internal(problem: impl std::fmt::Display) -> Self {
        eprintln!("logseam: {problem}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong on the server")
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let Self(status, mut body) = self;
        body["status"] = status.as_u16().into();
        body["title"] = status.canonical_reason().into();
        (status, [(CONTENT_TYPE, "application/problem+json")], body.to_string()).into_response()
    }
}

/// Runs something that keeps a core busy or waits for the disk, away from the threads that serve
/// everyone else.
async fn work<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> Result<T, Problem> {
    spawn_blocking(job).await.map_err(Problem::internal)
}

async fn add_events(State(app): State<App>, headers: HeaderMap, body: String) -> Result<Response, Problem> {
    // Browsers let any page send plain text anywhere, but ask first before they send this.
    let kind = headers
        .get(CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .unwrap_or_default();
    if !["application/x-ndjson", "application/json"]
        .iter()
        .any(|allowed| kind.starts_with(allowed))
    {
        return Err(Problem::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send application/x-ndjson: one JSON object per line",
        ));
    }

    work(move || {
        let now = Utc::now().timestamp_millis();
        let mut events = Vec::new();
        let mut refused = 0;
        let mut problems = Vec::new();
        for (i, line) in body.lines().enumerate().filter(|(_, line)| !line.trim().is_empty()) {
            match ingest::parse(line, now) {
                Ok(event) => events.push(event),
                Err(reason) => {
                    refused += 1;
                    if problems.len() < EXPLAINED {
                        problems.push(json!({ "line": i + 1, "reason": reason }));
                    }
                }
            }
        }
        let stored = events.len();
        app.append(events).map_err(Problem::internal)?;
        let status = if stored == 0 && refused > 0 {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::OK
        };
        Ok((
            status,
            Json(json!({ "stored": stored, "refused": refused, "problems": problems })),
        )
            .into_response())
    })
    .await?
}

#[derive(Deserialize)]
struct SearchParams {
    #[serde(default)]
    q: String,
    /// In milliseconds since 1970.
    from: Option<i64>,
    to: Option<i64>,
    events: Option<usize>,
}

impl SearchParams {
    fn request(self) -> Result<Request, Problem> {
        let query: Query = self.q.parse().map_err(|problem| Problem::in_query(&self.q, &problem))?;
        let mut request = Request::new(query);
        request.from = self.from;
        request.to = self.to;
        request.events = self.events.unwrap_or(request.events).min(MAX_EVENTS);
        Ok(request)
    }
}

async fn find(State(app): State<App>, Params(params): Params<SearchParams>) -> Result<Json<JsonValue>, Problem> {
    let request = params.request()?;
    work(move || {
        let start = Instant::now();
        let answer = search(&app.store.snapshot(), &request)
            .map_err(|problem| Problem::new(StatusCode::UNPROCESSABLE_ENTITY, problem))?;
        let took = start.elapsed();
        let mut body = answer_json(&request.query, &answer);
        body["took_ms"] = json!((took.as_secs_f64() * 10_000.0).round() / 10.0);
        Ok(Json(body))
    })
    .await?
}

async fn fields(State(app): State<App>, Params(params): Params<SearchParams>) -> Result<Json<JsonValue>, Problem> {
    let request = params.request()?;
    work(move || Json(facets(&app.store.snapshot(), &request).iter().map(facet_json).collect())).await
}

async fn stats(State(app): State<App>) -> Json<JsonValue> {
    let stats = app.store.stats();
    Json(json!({
        "events": stats.events,
        "bytes_on_disk": stats.bytes_on_disk,
        "first": stats.span.map(|span| span.0),
        "last": stats.span.map(|span| span.1),
    }))
}

/// Sends new events that match for as long as someone listens.
async fn live(
    State(app): State<App>,
    Params(params): Params<SearchParams>,
) -> Result<Sse<impl Stream<Item = Result<SentEvent, Infallible>>>, Problem> {
    let filter = params.request()?.query.filter;
    let stream = BroadcastStream::new(app.follow()).filter_map(move |batch| {
        Some(Ok(match batch {
            Ok(events) => {
                let matching: Vec<JsonValue> = events
                    .iter()
                    .filter(|event| filter.matches(event))
                    .map(event_json)
                    .collect();
                if matching.is_empty() {
                    return None;
                }
                SentEvent::default().data(JsonValue::from(matching).to_string())
            }
            Err(Lagged(batches)) => SentEvent::default().event("missed").data(batches.to_string()),
        }))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn answer_json(query: &Query, answer: &Answer) -> JsonValue {
    let histogram = &answer.histogram;
    json!({
        "matched": answer.matched,
        "searched": answer.searched_events,
        "blocks": answer.blocks,
        "skipped_blocks": answer.skipped_blocks,
        "histogram": {
            "start": histogram.start,
            "step": histogram.step,
            "levels": LEVELS,
            "bars": histogram.bars,
        },
        "events": answer.events.iter().map(event_json).collect::<Vec<_>>(),
        "table": query.table.as_ref().zip(answer.table.as_ref()).map(|(table, found)| json!({
            "by": table.by,
            "aggregates": table.aggregates.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "total_groups": found.total_groups,
            "groups": found.groups.iter().map(|group| json!({
                "key": group.key.iter().map(|part| part.as_ref().map(value_json)).collect::<Vec<_>>(),
                "values": group.values,
                "over_time": group.over_time,
            })).collect::<Vec<_>>(),
        })),
    })
}

fn facet_json(facet: &Facet) -> JsonValue {
    json!({
        "field": facet.field,
        "events": facet.events,
        "different": facet.different,
        "values": facet.values.iter().map(|(value, count)| json!([value_json(value), count])).collect::<Vec<_>>(),
        "range": facet.range,
    })
}

fn event_json(event: &Event) -> JsonValue {
    let fields: Map<String, JsonValue> = event
        .fields()
        .iter()
        .map(|(name, value)| (name.clone(), value_json(value)))
        .collect();
    json!({ "time": event.time, "fields": fields })
}

/// Whole numbers without a decimal point, so that a status is 200 and not 200.0.
fn value_json(value: &Value) -> JsonValue {
    match value {
        Value::Num(number) if number.fract() == 0.0 && number.abs() < 1e15 => json!(*number as i64),
        Value::Num(number) => json!(number),
        Value::Str(text) => json!(text),
    }
}
