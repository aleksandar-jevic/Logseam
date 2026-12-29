use std::error::Error;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use chrono::Utc;
use clap::Parser;
use logseam::demo::Shop;
use logseam::{App, app};
use logseam_engine::{Options, Store, StoreError};
use tokio::net::TcpListener;
use tokio::task::spawn_blocking;
use tokio::time::{MissedTickBehavior, interval};

const HOUR: i64 = 3_600_000;

/// The demo starts with this much history, and with the last bad release this long ago.
const DEMO_HISTORY: i64 = 12 * HOUR;
const DEMO_RELEASE: i64 = HOUR;

/// Collects log events and finds them again, fast.
#[derive(Parser)]
#[command(version)]
struct Arguments {
    /// The folder for the events
    #[arg(long, default_value = "data")]
    data: PathBuf,
    /// The address to listen on. There is no login, so think twice before you open it to a network
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST))]
    host: IpAddr,
    #[arg(long, env, default_value_t = 3000)]
    port: u16,
    /// Delete events that are older than this many hours. This goes by the file, and one holds about
    /// 130,000 events, so some stay a little longer
    #[arg(long, value_name = "HOURS", value_parser = clap::value_parser!(u32).range(1..))]
    keep: Option<u32>,
    /// Fill the folder with the events of a made-up web shop, and keep them coming
    #[arg(long)]
    demo: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Arguments::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("logseam: {problem}");
            ExitCode::FAILURE
        }
    }
}

async fn run(arguments: Arguments) -> Result<(), Box<dyn Error>> {
    let state = App::new(Store::open(&arguments.data, Options::default())?);
    let address = (arguments.host, arguments.port);
    let listener = TcpListener::bind(address)
        .await
        .map_err(|problem| format!("can't listen on port {}: {problem}", address.1))?;

    if arguments.demo {
        let now = Utc::now().timestamp_millis();
        // Goes on where an earlier demo stopped, but doesn't make up days that nobody watched.
        let last = state.store.stats().span.map_or(i64::MIN, |span| span.1);
        let mut shop = Shop::new(
            now as u64,
            last.saturating_add(1).max(now - DEMO_HISTORY),
            now - DEMO_RELEASE,
        );
        println!("Making up some history ...");
        let filled = state.clone();
        let shop = spawn_blocking(move || filled.append(shop.until(now)).map(|()| shop)).await??;
        tokio::spawn(go_on(state.clone(), shop));
    }
    if let Some(hours) = arguments.keep {
        tokio::spawn(forget(state.clone(), i64::from(hours) * HOUR));
    }

    println!(
        "Logseam has {} events. Open http://{}",
        state.store.stats().events,
        listener.local_addr()?
    );
    // Everything is on the disk already, so there is nothing to finish. Waiting for open live views
    // would take forever.
    tokio::select! {
        result = axum::serve(listener, app(state)) => result?,
        _ = tokio::signal::ctrl_c() => println!("Stopped"),
    }
    Ok(())
}

async fn go_on(state: App, mut shop: Shop) {
    let mut ticks = interval(Duration::from_millis(400));
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let state = state.clone();
        let events = shop.until(Utc::now().timestamp_millis());
        report(spawn_blocking(move || state.append(events)).await);
    }
}

async fn forget(state: App, age: i64) {
    let mut ticks = interval(Duration::from_secs(60));
    loop {
        ticks.tick().await;
        let state = state.clone();
        let before = Utc::now().timestamp_millis() - age;
        report(spawn_blocking(move || state.store.forget_before(before).map(|_| ())).await);
    }
}

fn report(result: Result<Result<(), StoreError>, tokio::task::JoinError>) {
    match result {
        Ok(Ok(())) => {}
        Ok(Err(problem)) => eprintln!("logseam: {problem}"),
        Err(problem) => eprintln!("logseam: {problem}"),
    }
}
