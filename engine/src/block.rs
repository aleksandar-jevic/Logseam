//! A few thousand events, turned on their side: all times together, all levels together, and so on.
//! What belongs together looks alike, so it packs well, and a search reads only the columns it needs.

use std::collections::BTreeMap;

use crate::bits::{Bitmap, Packed};
use crate::bytes::{Malformed, Reader, Writer};
use crate::column::{Numbers, Texts};
use crate::event::{Event, Value};

/// No block that this program writes comes near this.
const MAX_ROWS: usize = 1 << 20;

#[derive(Debug, PartialEq)]
pub struct Block {
    pub len: usize,
    pub min_time: i64,
    pub max_time: i64,
    /// The time from each event to the next.
    steps: Packed,
    /// Sorted by name.
    fields: Vec<Field>,
}

/// A field may hold a number in one event and a text in another, so it can have both columns.
#[derive(Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub texts: Option<Texts>,
    pub numbers: Option<Numbers>,
}

impl Block {
    /// Packs the events in order of time. There must be at least one.
    pub fn new(events: &[Event]) -> Self {
        let len = events.len();
        let mut sorted: Vec<&Event> = events.iter().collect();
        sorted.sort_by_key(|event| event.time);

        let mut last = sorted[0].time;
        let steps: Vec<u64> = sorted
            .iter()
            .map(|event| event.time.wrapping_sub(std::mem::replace(&mut last, event.time)) as u64)
            .collect();

        #[derive(Default)]
        struct Rows<'a> {
            texts: Vec<(usize, &'a str)>,
            numbers: Vec<(usize, f64)>,
        }
        let mut columns: BTreeMap<&str, Rows> = BTreeMap::new();
        for (row, event) in sorted.iter().enumerate() {
            for (name, value) in event.fields() {
                let rows = columns.entry(name).or_default();
                match value {
                    Value::Str(text) => rows.texts.push((row, text)),
                    Value::Num(number) => rows.numbers.push((row, *number)),
                }
            }
        }
        let fields = columns
            .into_iter()
            .map(|(name, rows)| Field {
                name: name.to_owned(),
                texts: (!rows.texts.is_empty()).then(|| Texts::new(len, &rows.texts)),
                numbers: (!rows.numbers.is_empty()).then(|| Numbers::new(len, &rows.numbers)),
            })
            .collect();

        Self {
            len,
            min_time: sorted[0].time,
            max_time: last,
            steps: Packed::new(&steps),
            fields,
        }
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    pub fn field(&self, name: &str) -> Option<&Field> {
        let at = self
            .fields
            .binary_search_by(|field| field.name.as_str().cmp(name))
            .ok()?;
        Some(&self.fields[at])
    }

    /// The time of every row. They are worked out on the way and never all kept: with many threads at
    /// work, asking for memory again and again would take longer than the work itself.
    pub fn times(&self) -> impl Iterator<Item = i64> {
        let mut time = self.min_time;
        self.steps.iter().map(move |step| {
            time = time.wrapping_add(step as i64);
            time
        })
    }

    /// The rows from a time up to, but not including, another. Nothing if there can't be any.
    pub fn between(&self, from: i64, to: i64) -> Option<Bitmap> {
        if self.max_time < from || self.min_time >= to {
            return None;
        }
        if from <= self.min_time && self.max_time < to {
            return Some(Bitmap::all(self.len));
        }
        Some(Bitmap::collect(self.times().map(|time| from <= time && time < to)))
    }

    /// Puts the events of some rows, given in order, back together.
    pub fn read(&self, rows: &[usize]) -> Vec<Event> {
        let times: Vec<i64> = self.times().collect();
        let mut wanted = Bitmap::none(self.len);
        rows.iter().for_each(|&row| wanted.set(row));
        let mut fields: Vec<Vec<(&str, Value)>> = vec![Vec::new(); rows.len()];
        for field in &self.fields {
            if let Some(texts) = &field.texts {
                for (event, text) in fields.iter_mut().zip(texts.read(rows)) {
                    event.extend(text.map(|text| (field.name.as_str(), Value::Str(text))));
                }
            }
            if let Some(numbers) = &field.numbers {
                numbers.for_each(&wanted, |row, number| {
                    let at = rows.binary_search(&row).expect("only these rows are wanted");
                    fields[at].push((field.name.as_str(), Value::Num(number)));
                });
            }
        }
        rows.iter()
            .zip(fields)
            .map(|(&row, fields)| Event::new(times[row], fields))
            .collect()
    }

    pub fn write(&self) -> Vec<u8> {
        let mut out = Writer::default();
        out.size(self.len);
        out.i64(self.min_time);
        out.i64(self.max_time);
        out.packed(&self.steps);
        out.size(self.fields.len());
        for field in &self.fields {
            out.str(&field.name);
            out.u8(u8::from(field.texts.is_some()) | u8::from(field.numbers.is_some()) << 1);
            if let Some(texts) = &field.texts {
                texts.write(&mut out);
            }
            if let Some(numbers) = &field.numbers {
                numbers.write(&mut out);
            }
        }
        out.0
    }

    pub fn load(bytes: &[u8]) -> Result<Self, Malformed> {
        let mut from = Reader(bytes);
        let len = from.size()?;
        if len == 0 || len > MAX_ROWS {
            return Err(Malformed);
        }
        let (min_time, max_time) = (from.i64()?, from.i64()?);
        let steps = from.packed()?;
        if steps.len() != len {
            return Err(Malformed);
        }
        let count = from.count()?;
        let mut fields = Vec::with_capacity(count);
        for _ in 0..count {
            let name = from.str()?.to_owned();
            let kinds = from.u8()?;
            fields.push(Field {
                name,
                texts: if kinds & 1 != 0 {
                    Some(Texts::load(&mut from, len)?)
                } else {
                    None
                },
                numbers: if kinds & 2 != 0 {
                    Some(Numbers::load(&mut from, len)?)
                } else {
                    None
                },
            });
        }
        let is_sorted = fields.is_sorted_by(|a, b| a.name < b.name);
        (from.is_empty() && is_sorted)
            .then_some(Self {
                len,
                min_time,
                max_time,
                steps,
                fields,
            })
            .ok_or(Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events() -> Vec<Event> {
        (0..500_i32)
            .map(|i| {
                let mut fields = vec![
                    ("level", Value::from(["info", "warn"][i as usize % 2])),
                    ("message", format!("Request {} took {i} ms", i * 31).into()),
                    ("ms", f64::from(i - 250).into()),
                ];
                // A field that is a number here, a text there, and missing elsewhere.
                match i % 3 {
                    0 => fields.push(("code", 0.5.into())),
                    1 => fields.push(("code", "none".into())),
                    _ => {}
                }
                Event::new(i64::from(i * 37 % 500), fields)
            })
            .collect()
    }

    #[test]
    fn events_come_back_as_they_went_in_and_in_order_of_time() {
        let block = Block::new(&events());
        let mut expected = events();
        expected.sort_by_key(|event| event.time);
        assert_eq!(block.read(&(0..500).collect::<Vec<_>>()), expected);
        assert_eq!(
            block.read(&[3, 77, 499]),
            [&expected[3], &expected[77], &expected[499]].map(Clone::clone)
        );
    }

    #[test]
    fn blocks_survive_being_written() {
        let block = Block::new(&events());
        assert_eq!(Block::load(&block.write()), Ok(block));
    }

    #[test]
    fn damaged_bytes_are_an_error_and_never_a_crash() {
        let bytes = Block::new(&events()[..60]).write();
        for length in 0..bytes.len() {
            assert_eq!(Block::load(&bytes[..length]), Err(Malformed), "cut to {length}");
        }
        for at in 0..bytes.len() {
            for flip in [0x01, 0x80, 0xff] {
                let mut damaged = bytes.clone();
                damaged[at] ^= flip;
                // Some damage still makes a valid block. Reading that must work, too.
                if let Ok(block) = Block::load(&damaged) {
                    block.read(&(0..block.len).collect::<Vec<_>>());
                }
            }
        }
    }

    #[test]
    fn extreme_times_fit() {
        let block = Block::new(&[i64::MAX, 0, i64::MIN].map(|time| Event::new(time, [("a", 1.0.into())])));
        assert_eq!(block.times().collect::<Vec<_>>(), [i64::MIN, 0, i64::MAX]);
        assert_eq!(block.between(0, 1).map(|rows| rows.count()), Some(1));
    }
}
