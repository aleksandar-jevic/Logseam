//! What is left after a crash, wherever it hits.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use logseam_engine::{Event, Options, Query, Request, Store, StoreError, search};

const SMALL: Options = Options {
    block_events: 10,
    segment_blocks: 3,
};

fn events(numbers: std::ops::Range<usize>) -> Vec<Event> {
    numbers
        .map(|i| {
            Event::new(
                i as i64,
                [("message", format!("Event {i}").into()), ("i", (i as f64).into())],
            )
        })
        .collect()
}

fn open(dir: &Path) -> Store {
    Store::open(dir, SMALL).unwrap()
}

/// All events in the store, oldest first.
fn everything(store: &Store) -> Vec<Event> {
    let request = Request {
        events: usize::MAX,
        ..Request::new("".parse::<Query>().unwrap())
    };
    let mut events = search(&store.snapshot(), &request).unwrap().events;
    events.reverse();
    events
}

fn files(dir: &Path, kind: &str) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    files.retain(|path| path.extension().is_some_and(|other| other == kind));
    files.sort();
    files
}

#[test]
fn a_write_cut_short_at_any_byte_loses_only_itself() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    store.append(events(0..5)).unwrap();
    let wal = files(dir.path(), "wal").remove(0);
    let whole = fs::metadata(&wal).unwrap().len() as usize;
    store.append(events(5..8)).unwrap();
    drop(store);
    let bytes = fs::read(&wal).unwrap();

    for length in whole..bytes.len() {
        fs::write(&wal, &bytes[..length]).unwrap();
        let store = open(dir.path());
        assert_eq!(everything(&store), events(0..5), "cut to {length} bytes");
        // What comes next must not end up behind the remains.
        store.append(events(5..6)).unwrap();
        drop(store);
        assert_eq!(everything(&open(dir.path())), events(0..6));
    }
}

#[test]
fn zeros_at_the_end_are_not_events() {
    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).append(events(0..5)).unwrap();
    let wal = files(dir.path(), "wal").remove(0);
    let mut bytes = fs::read(&wal).unwrap();
    bytes.extend([0; 4096]);
    fs::write(&wal, bytes).unwrap();
    assert_eq!(everything(&open(dir.path())), events(0..5));
}

#[test]
fn a_crash_between_writing_a_segment_and_removing_its_log_counts_nothing_twice() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    store.append(events(0..29)).unwrap();
    let wal = files(dir.path(), "wal").remove(0);
    store.append(events(29..30)).unwrap();
    assert_eq!(files(dir.path(), "seg").len(), 1);
    assert!(!wal.exists());
    drop(store);

    // The old log is back, and so is a segment that was never finished.
    fs::write(&wal, b"whatever it held is in the segment").unwrap();
    fs::write(dir.path().join("00000002.tmp"), b"half a seg").unwrap();
    assert_eq!(everything(&open(dir.path())), events(0..30));
    assert!(!wal.exists() && files(dir.path(), "tmp").is_empty());
}

#[test]
fn a_damaged_segment_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    open(dir.path()).append(events(0..30)).unwrap();
    let segment = files(dir.path(), "seg").remove(0);
    let mut bytes = fs::read(&segment).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    fs::write(&segment, bytes).unwrap();
    assert!(matches!(Store::open(dir.path(), SMALL), Err(StoreError::Damaged(path)) if path == segment));
}

#[test]
fn a_folder_has_one_owner() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    assert!(matches!(Store::open(dir.path(), SMALL), Err(StoreError::InUse(_))));
    drop(store);
    open(dir.path());
}

#[test]
fn old_files_can_be_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    store.append(events(0..95)).unwrap();
    assert_eq!(store.forget_before(60).unwrap(), 2);
    assert_eq!(everything(&store), events(60..95));
    drop(store);
    assert_eq!(everything(&open(dir.path())), events(60..95));
}

#[test]
fn nothing_disappears_while_many_read_and_write() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let is_done = AtomicBool::new(false);
    thread::scope(|scope| {
        let writers: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| (0..50).for_each(|i| store.append(events(i * 5..i * 5 + 5)).unwrap())))
            .collect();
        scope.spawn(|| {
            let mut last = 0;
            while !is_done.load(Ordering::Relaxed) {
                let count = everything(&store).len();
                assert!(count >= last, "events disappeared");
                last = count;
            }
        });
        writers.into_iter().for_each(|writer| writer.join().unwrap());
        is_done.store(true, Ordering::Relaxed);
    });
    assert_eq!(store.stats().events, 1000);
}
