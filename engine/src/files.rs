//! What is on disk.
//!
//! Both kinds of files are made of frames: a length, a checksum, and that many bytes.
//!
//! * `00000007.wal` has the events that arrived last, in the order they came. It only grows.
//! * `00000007.seg` has the packed blocks that take its place once there are enough of them.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::block::Block;
use crate::bytes::{Malformed, Reader, Writer};
use crate::event::{Event, Value};

const SEGMENT: &[u8; 8] = b"LOGSEAM\x01";
const HEADER: usize = 8;

fn frame(payload: &[u8]) -> io::Result<Vec<u8>> {
    let length = u32::try_from(payload.len()).map_err(io::Error::other)?;
    let mut frame = Vec::with_capacity(HEADER + payload.len());
    frame.extend_from_slice(&length.to_le_bytes());
    frame.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

fn next_frame<'a>(from: &mut Reader<'a>) -> Result<&'a [u8], Malformed> {
    let length = from.u32()? as usize;
    let checksum = from.u32()?;
    let payload = from.take(length)?;
    // After a power cut, a file can end in zeros. Those would pass for empty frames.
    if length > 0 && crc32fast::hash(payload) == checksum {
        Ok(payload)
    } else {
        Err(Malformed)
    }
}

/// The write-ahead log. Events are safe here before anyone is told that they are.
pub struct Wal {
    file: File,
    pub path: PathBuf,
    /// Up to here, everything is known to be whole.
    pub size: u64,
}

impl Wal {
    /// Opens or creates the file and returns the events in it. If the last write was cut short, the
    /// rest of it is removed: nobody was told that those events were stored.
    pub fn open(path: PathBuf) -> io::Result<(Self, Vec<Event>)> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;

        let mut events = Vec::new();
        let mut from = Reader(&bytes);
        let mut size = 0;
        while let Ok(some) = next_frame(&mut from).and_then(read_events) {
            events.extend(some);
            size = bytes.len() - from.0.len();
        }

        let mut wal = Self {
            file,
            path,
            size: size as u64,
        };
        if size < bytes.len() {
            wal.go_back()?;
        }
        wal.file.seek(SeekFrom::End(0))?;
        Ok((wal, events))
    }

    /// Returns once the events are on the disk itself, and not just on their way to it.
    pub fn append(&mut self, events: &[Event]) -> io::Result<()> {
        let frame = frame(&write_events(events))?;
        if let Err(problem) = self.file.write_all(&frame).and_then(|()| self.file.sync_data()) {
            // Half a frame would hide everything that comes after it.
            self.go_back()?;
            return Err(problem);
        }
        self.size += frame.len() as u64;
        Ok(())
    }

    fn go_back(&mut self) -> io::Result<()> {
        self.file.set_len(self.size)?;
        self.file.seek(SeekFrom::Start(self.size))?;
        self.file.sync_data()
    }
}

fn write_events(events: &[Event]) -> Vec<u8> {
    let mut out = Writer::default();
    out.size(events.len());
    for event in events {
        out.i64(event.time);
        out.size(event.fields().len());
        for (name, value) in event.fields() {
            out.str(name);
            match value {
                Value::Num(number) => {
                    out.u8(0);
                    out.f64(*number);
                }
                Value::Str(text) => {
                    out.u8(1);
                    out.str(text);
                }
            }
        }
    }
    out.0
}

fn read_events(bytes: &[u8]) -> Result<Vec<Event>, Malformed> {
    let mut from = Reader(bytes);
    let count = from.count()?;
    (0..count)
        .map(|_| {
            let time = from.i64()?;
            let fields = from.count()?;
            let fields = (0..fields)
                .map(|_| {
                    let name = from.str()?;
                    let value = if from.u8()? == 0 {
                        Value::Num(from.f64()?)
                    } else {
                        from.str()?.into()
                    };
                    Ok((name, value))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Event::new(time, fields))
        })
        .collect()
}

/// Writes the blocks so that the file is either there as a whole or not at all. Returns its size.
pub fn write_segment<'a>(path: &Path, blocks: impl ExactSizeIterator<Item = &'a Block>) -> io::Result<u64> {
    let mut bytes = SEGMENT.to_vec();
    bytes.extend_from_slice(&(blocks.len() as u64).to_le_bytes());
    for block in blocks {
        bytes.extend(frame(&block.write())?);
    }
    let unfinished = path.with_extension("tmp");
    let mut file = File::create(&unfinished)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&unfinished, path)?;
    // On Unix, the new name has to reach the disk as well.
    #[cfg(unix)]
    File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?;
    Ok(bytes.len() as u64)
}

pub fn read_segment(bytes: &[u8]) -> Result<Vec<Block>, Malformed> {
    let mut from = Reader(bytes);
    if from.take(SEGMENT.len())? != SEGMENT {
        return Err(Malformed);
    }
    let count = from.u64()?;
    let blocks = (0..count)
        .map(|_| Block::load(next_frame(&mut from)?))
        .collect::<Result<Vec<_>, _>>()?;
    if from.is_empty() && !blocks.is_empty() {
        Ok(blocks)
    } else {
        Err(Malformed)
    }
}
