use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

use crate::block::Block;
use crate::event::Event;
use crate::files::{Wal, read_segment, write_segment};
use crate::parallel;

/// How events are cut into pieces. The defaults suit almost everyone; tests use tiny ones.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Events in a block. More pack better, fewer can be skipped more precisely.
    pub block_events: usize,
    /// Blocks in a file.
    pub segment_blocks: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            block_events: 8192,
            segment_blocks: 16,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}: {1}")]
    Io(PathBuf, io::Error),
    #[error("{0} is damaged. Move it elsewhere to go on without it")]
    Damaged(PathBuf),
    #[error("{0} is in use by another program")]
    InUse(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub events: usize,
    pub bytes_on_disk: u64,
    /// The times of the first and last event.
    pub span: Option<(i64, i64)>,
}

/// A folder of events.
///
/// Many threads can read and write at the same time. Writers take turns, and readers never wait for
/// the disk: they work on a [`Snapshot`], which stays as it is while new events arrive.
pub struct Store {
    dir: PathBuf,
    options: Options,
    writer: Mutex<Writer>,
    state: RwLock<State>,
    /// Keeps other programs out for as long as it is open.
    _lock: File,
}

struct Writer {
    wal: Wal,
    number: u64,
}

#[derive(Default)]
struct State {
    segments: Vec<Segment>,
    /// Full blocks that are not in a segment yet.
    blocks: Vec<Arc<Block>>,
    /// The latest events, too few for a block.
    rest: Arc<Vec<Event>>,
    wal_bytes: u64,
}

struct Segment {
    path: PathBuf,
    blocks: Vec<Arc<Block>>,
    bytes: u64,
}

/// All events at one moment. Making one is cheap: the blocks are shared and not copied.
#[derive(Clone)]
pub struct Snapshot {
    pub(crate) blocks: Vec<Arc<Block>>,
}

impl Snapshot {
    pub fn events(&self) -> usize {
        self.blocks.iter().map(|block| block.len).sum()
    }

    /// The times of the first and last event.
    pub fn span(&self) -> Option<(i64, i64)> {
        let first = self.blocks.iter().map(|block| block.min_time).min()?;
        let last = self.blocks.iter().map(|block| block.max_time).max()?;
        Some((first, last))
    }
}

impl Store {
    /// Opens the folder, or makes a new one, and picks up where it was left, even after a crash.
    pub fn open(dir: impl Into<PathBuf>, options: Options) -> Result<Self, StoreError> {
        assert!(options.block_events > 0 && options.segment_blocks > 0);
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(at(&dir))?;
        let lock_path = dir.join("lock");
        let lock = File::create(&lock_path).map_err(at(&lock_path))?;
        lock.try_lock().map_err(|problem| match problem {
            fs::TryLockError::WouldBlock => StoreError::InUse(dir.clone()),
            fs::TryLockError::Error(problem) => StoreError::Io(lock_path, problem),
        })?;

        let mut segments = Vec::new();
        let mut wals = Vec::new();
        for entry in fs::read_dir(&dir).map_err(at(&dir))? {
            let path = entry.map_err(at(&dir))?.path();
            let number = path.file_stem().and_then(|name| name.to_str()?.parse::<u64>().ok());
            match (number, path.extension().and_then(|kind| kind.to_str())) {
                (Some(number), Some("seg")) => segments.push((number, path)),
                (Some(number), Some("wal")) => wals.push((number, path)),
                // A segment that was never finished. Its events are still in the log.
                (Some(_), Some("tmp")) => fs::remove_file(&path).map_err(at(&path))?,
                _ => {}
            }
        }
        segments.sort();
        let last_segment = segments.last().map_or(0, |segment| segment.0);
        let mut number = last_segment + 1;
        for (wal, path) in wals {
            if wal <= last_segment {
                // The crash came after the segment was written and before the log was removed.
                fs::remove_file(&path).map_err(at(&path))?;
            } else {
                number = number.max(wal);
            }
        }

        let segments = parallel::map(segments.len(), |i| load(&segments[i].1))
            .into_iter()
            .collect::<Result<_, _>>()?;
        let wal_path = path(&dir, number, "wal");
        let (wal, events) = Wal::open(wal_path.clone()).map_err(at(&wal_path))?;
        let state = State {
            segments,
            wal_bytes: wal.size,
            ..State::default()
        };
        let store = Self {
            dir,
            options,
            writer: Mutex::new(Writer { wal, number }),
            state: RwLock::new(state),
            _lock: lock,
        };
        store.add(&mut store.writer(), events)?;
        Ok(store)
    }

    /// Stores the events. They are on the disk when this returns.
    pub fn append(&self, mut events: Vec<Event>) -> Result<(), StoreError> {
        let mut writer = self.writer();
        while !events.is_empty() {
            // Every log becomes exactly one segment, so the events are cut where the segment ends.
            let later = events.split_off(self.room(&self.read()).min(events.len()));
            let wal = &mut writer.wal;
            wal.append(&events).map_err(at(&wal.path))?;
            self.add(&mut writer, events)?;
            events = later;
        }
        Ok(())
    }

    /// How many more events fit in the current segment.
    fn room(&self, state: &State) -> usize {
        self.options.block_events * (self.options.segment_blocks - state.blocks.len()) - state.rest.len()
    }

    /// Makes events visible that are already in the log.
    fn add(&self, writer: &mut Writer, mut events: Vec<Event>) -> Result<(), StoreError> {
        self.write().wal_bytes = writer.wal.size;
        while !events.is_empty() {
            let room = self.options.block_events - self.read().rest.len();
            let later = events.split_off(room.min(events.len()));
            let is_full = events.len() == room;
            // If someone is reading them right now, this makes a copy and leaves theirs alone.
            Arc::make_mut(&mut self.write().rest).append(&mut events);
            events = later;

            if is_full {
                // Only this thread writes, so the lock isn't needed for the slow part.
                let rest = Arc::clone(&self.read().rest);
                let block = Arc::new(Block::new(&rest));
                let mut state = self.write();
                state.blocks.push(block);
                state.rest = Arc::default();
                let blocks = (state.blocks.len() == self.options.segment_blocks).then(|| state.blocks.clone());
                drop(state);
                if let Some(blocks) = blocks {
                    self.finish_segment(writer, blocks)?;
                }
            }
        }
        Ok(())
    }

    fn finish_segment(&self, writer: &mut Writer, blocks: Vec<Arc<Block>>) -> Result<(), StoreError> {
        let segment_path = path(&self.dir, writer.number, "seg");
        let bytes = write_segment(&segment_path, blocks.iter().map(Arc::as_ref)).map_err(at(&segment_path))?;

        let wal_path = path(&self.dir, writer.number + 1, "wal");
        let (wal, _) = Wal::open(wal_path.clone()).map_err(at(&wal_path))?;
        let finished = std::mem::replace(&mut writer.wal, wal);
        writer.number += 1;

        let mut state = self.write();
        state.segments.push(Segment {
            path: segment_path,
            blocks,
            bytes,
        });
        state.blocks.clear();
        state.wal_bytes = 0;
        drop(state);

        let finished_path = finished.path.clone();
        drop(finished);
        fs::remove_file(&finished_path).map_err(at(&finished_path))
    }

    pub fn snapshot(&self) -> Snapshot {
        let state = self.read();
        let mut blocks: Vec<_> = state
            .segments
            .iter()
            .flat_map(|segment| &segment.blocks)
            .cloned()
            .collect();
        blocks.extend(state.blocks.iter().cloned());
        let rest = Arc::clone(&state.rest);
        drop(state);
        // Packing the last few events as well means that there is only one way to search.
        if !rest.is_empty() {
            blocks.push(Arc::new(Block::new(&rest)));
        }
        Snapshot { blocks }
    }

    pub fn stats(&self) -> Stats {
        let state = self.read();
        let blocks = || {
            state
                .segments
                .iter()
                .flat_map(|segment| &segment.blocks)
                .chain(&state.blocks)
        };
        let times = || state.rest.iter().map(|event| event.time);
        let first = blocks().map(|block| block.min_time).chain(times()).min();
        let last = blocks().map(|block| block.max_time).chain(times()).max();
        Stats {
            events: blocks().map(|block| block.len).sum::<usize>() + state.rest.len(),
            bytes_on_disk: state.segments.iter().map(|segment| segment.bytes).sum::<u64>() + state.wal_bytes,
            span: first.zip(last),
        }
    }

    /// Deletes the files that have only events from before this time.
    pub fn forget_before(&self, time: i64) -> Result<usize, StoreError> {
        let _writer = self.writer();
        let old = |segment: &mut Segment| segment.blocks.iter().all(|block| block.max_time < time);
        let old: Vec<Segment> = self.write().segments.extract_if(.., old).collect();
        for segment in &old {
            fs::remove_file(&segment.path).map_err(at(&segment.path))?;
        }
        Ok(old.len())
    }

    // Nothing in here leaves the state half changed, so a panic in another thread is no reason to stop.

    fn writer(&self) -> MutexGuard<'_, Writer> {
        self.writer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }
}

fn load(path: &Path) -> Result<Segment, StoreError> {
    let bytes = fs::read(path).map_err(at(path))?;
    let blocks = read_segment(&bytes).map_err(|_| StoreError::Damaged(path.to_owned()))?;
    Ok(Segment {
        path: path.to_owned(),
        blocks: blocks.into_iter().map(Arc::new).collect(),
        bytes: bytes.len() as u64,
    })
}

fn path(dir: &Path, number: u64, kind: &str) -> PathBuf {
    dir.join(format!("{number:08}.{kind}"))
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> StoreError {
    let path = path.to_owned();
    move |problem| StoreError::Io(path, problem)
}
