//! Compressed columnar storage and search for log events.
//!
//! Events go into a [`Store`], which writes them to a log on disk first, and packs them into
//! compressed columns as they add up. A [`Query`] is parsed from text and answered by [`search`],
//! which looks at many blocks at once and skips those that can't contain a match.
//!
//! ```
//! use logseam_engine::{Event, Options, Query, Request, Store, search};
//!
//! let dir = tempfile::tempdir()?;
//! let store = Store::open(dir.path(), Options::default())?;
//! store.append(vec![
//!     Event::new(1_000, [("level", "info".into()), ("message", "Order 17 paid".into())]),
//!     Event::new(2_000, [("level", "error".into()), ("message", "Payment timed out".into())]),
//! ])?;
//!
//! let query: Query = "level = error and \"timed out\"".parse()?;
//! let answer = search(&store.snapshot(), &Request::new(query))?;
//! assert_eq!(answer.matched, 1);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod bits;
mod block;
mod bloom;
mod bytes;
mod column;
mod event;
mod files;
mod parallel;
mod query;
mod scan;
mod search;
mod sketch;
mod store;

pub use event::{Event, Value};
pub use query::{Aggregate, Filter, Function, Literal, Op, Query, QueryError, Table};
pub use search::{Answer, Facet, Group, Histogram, LEVELS, Request, SearchError, TableAnswer, facets, search};
pub use sketch::Sketch;
pub use store::{Options, Snapshot, Stats, Store, StoreError};
