use std::sync::Arc;

use logseam_engine::{Event, Store, StoreError};
use tokio::sync::broadcast;

/// So many batches may wait for a slow reader of the live view before it misses some.
const WAITING: usize = 256;

/// What all requests share.
#[derive(Clone)]
pub struct App {
    pub store: Arc<Store>,
    live: broadcast::Sender<Arc<Vec<Event>>>,
}

impl App {
    pub fn new(store: Store) -> Self {
        Self {
            store: Arc::new(store),
            live: broadcast::channel(WAITING).0,
        }
    }

    /// Stores the events and then shows them to everyone who follows live. Waits for the disk, so it
    /// must not be called from async code directly.
    pub fn append(&self, events: Vec<Event>) -> Result<(), StoreError> {
        let copy = (self.live.receiver_count() > 0).then(|| Arc::new(events.clone()));
        self.store.append(events)?;
        if let Some(events) = copy {
            // Fails only if the last reader has just left.
            let _ = self.live.send(events);
        }
        Ok(())
    }

    pub fn follow(&self) -> broadcast::Receiver<Arc<Vec<Event>>> {
        self.live.subscribe()
    }
}
