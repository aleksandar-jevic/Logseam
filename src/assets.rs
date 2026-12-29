//! The web page. It is part of the program, so there is only one file to copy to a server.

use axum::Router;
use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::response::IntoResponse;
use axum::routing::get;

/// Log lines come from anywhere. Even if one got into the page as code, the browser wouldn't run it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self'; \
    connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

const FILES: [(&str, &str, &[u8]); 10] = [
    ("/", "text/html; charset=utf-8", include_bytes!("../assets/index.html")),
    (
        "/app.css",
        "text/css; charset=utf-8",
        include_bytes!("../assets/app.css"),
    ),
    (
        "/app.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../assets/app.js"),
    ),
    (
        "/charts.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../assets/charts.js"),
    ),
    (
        "/results.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../assets/results.js"),
    ),
    (
        "/query.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../assets/query.js"),
    ),
    (
        "/page.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../assets/page.js"),
    ),
    ("/icon.svg", "image/svg+xml", include_bytes!("../assets/icon.svg")),
    (
        "/plex-sans.woff2",
        "font/woff2",
        include_bytes!("../assets/plex-sans.woff2"),
    ),
    (
        "/plex-mono.woff2",
        "font/woff2",
        include_bytes!("../assets/plex-mono.woff2"),
    ),
];

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    FILES.into_iter().fold(Router::new(), |router, (path, kind, content)| {
        let headers = [
            (CONTENT_TYPE, kind),
            (CACHE_CONTROL, "no-cache"),
            (CONTENT_SECURITY_POLICY, POLICY),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ];
        router.route(path, get(move || async move { (headers, content).into_response() }))
    })
}
