//! Talks to the server the way programs and browsers do.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use logseam::{App, app};
use logseam_engine::{Options, Store};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const LINES: &str = r#"{"time": "2026-12-14T08:00:00Z", "level": "info", "service": "shop", "message": "Order 1 placed", "took": 12}
{"time": "2026-12-14T08:00:01Z", "level": "error", "service": "bank", "message": "Zahlung für 1 timed out", "took": 3000.5}
{"time": "2026-12-14T08:00:02Z", "level": "info", "service": "shop", "message": "Order 2 placed", "took": 18}"#;

fn server() -> (Router, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), Options::default()).unwrap();
    (app(App::new(store)), dir)
}

async fn send(server: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = server.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn get(server: &Router, path: &str) -> (StatusCode, Value) {
    send(server, Request::get(path).body(Body::empty()).unwrap()).await
}

async fn add(server: &Router, lines: impl Into<Body>) -> (StatusCode, Value) {
    let request = Request::post("/api/events").header("content-type", "application/x-ndjson");
    send(server, request.body(lines.into()).unwrap()).await
}

#[tokio::test]
async fn finds_what_was_sent() {
    let (server, _dir) = server();
    let (status, stored) = add(&server, LINES).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stored, json!({ "stored": 3, "refused": 0, "problems": [] }));

    let (status, answer) = get(&server, "/api/search?q=took%20%3E%3D%2018&events=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["matched"], 2);
    assert_eq!(answer["searched"], 3);
    assert_eq!(
        answer["events"],
        json!([{
            "time": 1_797_235_202_000_i64,
            "fields": { "level": "info", "service": "shop", "message": "Order 2 placed", "took": 18 },
        }])
    );
    assert_eq!(answer["table"], Value::Null);

    let (_, stats) = get(&server, "/api/stats").await;
    assert_eq!(stats["events"], 3);
}

#[tokio::test]
async fn looks_only_at_the_time_that_was_asked_for() {
    let (server, _dir) = server();
    add(&server, LINES).await;
    let (_, answer) = get(&server, "/api/search?from=1797235201000&to=1797235202000").await;
    assert_eq!(answer["matched"], 1);
    assert_eq!(answer["events"][0]["fields"]["service"], "bank");
}

#[tokio::test]
async fn makes_a_table() {
    let (server, _dir) = server();
    add(&server, LINES).await;
    let (_, answer) = get(&server, "/api/search?q=%7C%20sum(took),%20count%20by%20service").await;
    let table = &answer["table"];
    assert_eq!(table["by"], json!(["service"]));
    assert_eq!(table["aggregates"], json!(["sum(took)", "count"]));
    let groups: Vec<_> = table["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| (&group["key"], &group["values"]))
        .collect();
    assert_eq!(
        groups,
        [
            (&json!(["bank"]), &json!([3000.5, 1.0])),
            (&json!(["shop"]), &json!([30.0, 2.0]))
        ]
    );
}

#[tokio::test]
async fn describes_the_fields() {
    let (server, _dir) = server();
    add(&server, LINES).await;
    let (_, fields) = get(&server, "/api/fields?q=service%20%3D%20shop").await;
    let took = fields
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["field"] == "took")
        .unwrap();
    assert_eq!(took["events"], 2);
    assert_eq!(took["range"], json!([12.0, 18.0]));
    assert_eq!(took["values"], json!([[12, 1], [18, 1]]));
}

#[tokio::test]
async fn points_at_the_mistake_in_a_query() {
    let (server, _dir) = server();
    // The letter ü is two bytes, but one letter for the browser.
    let (status, problem) = get(&server, "/api/search?q=f%C3%BCr%20and%20%7C%20cuont").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(problem["title"], "Bad Request");
    assert_eq!(problem["start"], 8);

    let deep = "(".repeat(20_000);
    let (status, _) = get(&server, &format!("/api/search?q={deep}")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn keeps_the_good_lines_and_explains_the_bad_ones() {
    let (server, _dir) = server();
    let (status, answer) = add(&server, "{\"message\": \"good\"}\n\nnot json\n[]\n").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((&answer["stored"], &answer["refused"]), (&json!(1), &json!(2)));
    assert_eq!(answer["problems"][0]["line"], 3);
    assert_eq!(
        answer["problems"][1],
        json!({ "line": 4, "reason": "not a JSON object" })
    );

    let (status, _) = add(&server, "not json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn refuses_what_any_web_page_could_send() {
    let (server, _dir) = server();
    let request = Request::post("/api/events").header("content-type", "text/plain");
    let (status, _) = send(&server, request.body(LINES.into()).unwrap()).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(get(&server, "/api/stats").await.1["events"], 0);

    let (status, _) = add(&server, vec![b' '; 17 * 1024 * 1024]).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn shows_matching_events_live() {
    let (server, _dir) = server();
    let request = Request::get("/api/live?q=level%20%3D%20error")
        .body(Body::empty())
        .unwrap();
    let mut body = server.clone().oneshot(request).await.unwrap().into_body();
    add(&server, "{\"level\": \"info\", \"message\": \"nothing to see\"}").await;
    add(&server, LINES).await;

    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .expect("nothing came");
    let text = String::from_utf8(frame.unwrap().unwrap().into_data().unwrap().to_vec()).unwrap();
    let events: Value = serde_json::from_str(text.strip_prefix("data: ").unwrap().trim()).unwrap();
    assert_eq!(events.as_array().unwrap().len(), 1);
    assert_eq!(events[0]["fields"]["message"], "Zahlung für 1 timed out");
}

#[tokio::test]
async fn brings_its_own_page() {
    let (server, _dir) = server();
    for path in [
        "/",
        "/app.css",
        "/app.js",
        "/charts.js",
        "/results.js",
        "/query.js",
        "/page.js",
        "/icon.svg",
    ] {
        let response = server
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let policy = response.headers()["content-security-policy"].to_str().unwrap();
        assert!(policy.contains("script-src 'self'") && !policy.contains("unsafe"));
    }
    assert_eq!(
        get(&server, "/health").await,
        (StatusCode::OK, json!({ "status": "ok" }))
    );
}
