//! The server around the engine: takes events in over HTTP, answers searches, follows new events
//! live, and brings its own web page.

mod api;
mod assets;
pub mod demo;
mod ingest;
mod state;

pub use api::app;
pub use state::App;
