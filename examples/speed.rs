//! Measures the engine with the events of the demo shop: `cargo run --release --example speed`

use std::error::Error;
use std::time::{Duration, Instant};

use logseam::demo::Shop;
use logseam_engine::{Event, Options, Request, Store, Value, search};

const HOURS: i64 = 100;

const QUERIES: [&str; 8] = [
    "",
    "level = error",
    "service = payments and duration_ms > 2000",
    "\"timed out\"",
    "footer",
    "trace = 0123456789abcdef",
    "| count, p95(duration_ms) by service",
    "status >= 500 | count by route, region",
];

/// What the event would take as a line of JSON.
fn json_size(event: &Event) -> usize {
    let fields = event.fields().iter().map(|(name, value)| {
        name.len() + 4 + value.to_string().len() + if matches!(value, Value::Str(_)) { 2 } else { 0 }
    });
    "{\"time\":\"2026-12-14T08:30:00.250Z\"}\n".len() + fields.sum::<usize>()
}

fn main() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), Options::default())?;
    let mut shop = Shop::new(1, 0, 0);
    let mut size = 0;
    let mut took = Duration::ZERO;
    for hour in 1..=HOURS {
        let events = shop.until(hour * 3_600_000);
        size += events.iter().map(json_size).sum::<usize>();
        for batch in events.chunks(5_000) {
            let batch = batch.to_vec();
            let start = Instant::now();
            store.append(batch)?;
            took += start.elapsed();
        }
    }
    let stats = store.stats();
    let megabytes = |bytes: f64| bytes / 1e6;
    println!(
        "{} events, {:.0} MB as JSON, {:.0} MB on disk",
        stats.events,
        megabytes(size as f64),
        megabytes(stats.bytes_on_disk as f64)
    );
    println!(
        "Stored {:.0} events a second\n",
        stats.events as f64 / took.as_secs_f64()
    );

    let snapshot = store.snapshot();
    println!("{:>9}  {:>9}  {:>14}  query", "time", "matches", "blocks skipped");
    for text in QUERIES {
        let request = Request::new(text.parse()?);
        let mut times: Vec<Duration> = Vec::new();
        let mut answer = None;
        for _ in 0..21 {
            let start = Instant::now();
            answer = Some(search(&snapshot, &request)?);
            times.push(start.elapsed());
        }
        times.sort();
        let answer = answer.expect("was searched");
        println!(
            "{:>6.1} ms  {:>9}  {:>7} of {:<4}  {}",
            times[times.len() / 2].as_secs_f64() * 1000.0,
            answer.matched,
            answer.skipped_blocks,
            answer.blocks,
            if text.is_empty() { "(everything)" } else { text },
        );
    }
    Ok(())
}
