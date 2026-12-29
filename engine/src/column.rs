//! One field of a block, stored on its own, in whichever form suits its values.

use std::cell::RefCell;
use std::collections::HashMap;

use memchr::memmem::Finder;

use crate::bits::{Bitmap, Packed};
use crate::bloom::Bloom;
use crate::bytes::{Malformed, Reader, Writer};
use crate::query::Op;

/// Whole numbers up to this survive as `f64` exactly.
const MAX_WHOLE: f64 = 9_007_199_254_740_992.0;

/// A column with this few different texts is always worth a dictionary.
const FEW: usize = 16;

/// The texts of a field.
#[derive(Debug, PartialEq)]
pub enum Texts {
    /// Few different values: each row has the number of its value, counted from 1. Zero means none.
    Dictionary { values: Vec<String>, codes: Packed },
    /// Mostly different values, one after the other and compressed together.
    Plain {
        present: Bitmap,
        lengths: Packed,
        bloom: Bloom,
        compressed: Vec<u8>,
        size: usize,
    },
}

impl Texts {
    /// Takes the rows that have a text, in order.
    pub fn new(len: usize, rows: &[(usize, &str)]) -> Self {
        let mut numbers: HashMap<&str, u64> = HashMap::new();
        let mut values = Vec::new();
        let mut codes = vec![0; len];
        let limit = FEW.max(rows.len() / 4);
        for &(row, text) in rows {
            codes[row] = *numbers.entry(text).or_insert_with(|| {
                values.push(text.to_owned());
                values.len() as u64
            });
            if values.len() > limit {
                return Self::plain(len, rows);
            }
        }
        Self::Dictionary {
            values,
            codes: Packed::new(&codes),
        }
    }

    fn plain(len: usize, rows: &[(usize, &str)]) -> Self {
        let mut present = Bitmap::none(len);
        let mut lengths = vec![0; len];
        let mut all = Vec::new();
        for &(row, text) in rows {
            present.set(row);
            lengths[row] = text.len() as u64;
            all.extend_from_slice(text.as_bytes());
        }
        Self::Plain {
            present,
            lengths: Packed::new(&lengths),
            bloom: Bloom::new(rows.iter().map(|row| row.1)),
            compressed: lz4_flex::block::compress(&all),
            size: all.len(),
        }
    }

    pub fn present(&self) -> Bitmap {
        match self {
            Self::Dictionary { codes, .. } => Bitmap::collect(codes.iter().map(|code| code != 0)),
            Self::Plain { present, .. } => present.clone(),
        }
    }

    /// The rows with exactly this text. Nothing means that no row can have it, found out without
    /// unpacking anything.
    pub fn equal_to(&self, wanted: &str) -> Option<Bitmap> {
        match self {
            Self::Dictionary { values, codes } => {
                let code = values.iter().position(|value| value == wanted)? as u64 + 1;
                Some(Bitmap::collect(codes.iter().map(|other| other == code)))
            }
            Self::Plain { present, bloom, .. } => {
                if !bloom.may_equal(wanted) {
                    return None;
                }
                self.unpacked(|all| {
                    let mut found = Bitmap::none(present.len());
                    self.ranges()
                        .filter(|(_, range)| &all[range.clone()] == wanted.as_bytes())
                        .for_each(|(row, _)| found.set(row));
                    Some(found)
                })
            }
        }
    }

    /// The rows with this somewhere in their text, in upper or lower case.
    pub fn containing(&self, part: &str) -> Option<Bitmap> {
        let part = part.to_ascii_lowercase();
        let finder = Finder::new(part.as_bytes());
        match self {
            Self::Dictionary { values, codes } => {
                let mut wanted = vec![false];
                wanted.extend(
                    values
                        .iter()
                        .map(|value| finder.find(value.to_ascii_lowercase().as_bytes()).is_some()),
                );
                wanted
                    .contains(&true)
                    .then(|| Bitmap::collect(codes.iter().map(|code| wanted[code as usize])))
            }
            Self::Plain { present, bloom, .. } => {
                if part.is_empty() {
                    return Some(present.clone());
                }
                if !bloom.may_contain(&part) {
                    return None;
                }
                // Searching all rows as one long text is far faster than searching each on its own.
                self.unpacked(|all| {
                    all.make_ascii_lowercase();
                    let mut found = Bitmap::none(present.len());
                    let mut rows = self.ranges();
                    let mut current = rows.next();
                    let mut from = 0;
                    while let Some(offset) = finder.find(&all[from..]) {
                        let start = from + offset;
                        while let Some((_, range)) = &current
                            && range.end <= start
                        {
                            current = rows.next();
                        }
                        let Some((row, range)) = &current else { break };
                        if start + part.len() <= range.end {
                            found.set(*row);
                            from = range.end;
                        } else {
                            // Half of it belongs to the next row.
                            from = start + 1;
                        }
                    }
                    Some(found)
                })
            }
        }
    }

    /// The texts of the given rows, which must be in order.
    pub fn read(&self, rows: &[usize]) -> Vec<Option<String>> {
        match self {
            Self::Dictionary { values, codes } => {
                let codes: Vec<u64> = codes.iter().collect();
                rows.iter()
                    .map(|&row| (codes[row] as usize).checked_sub(1).map(|at| values[at].clone()))
                    .collect()
            }
            Self::Plain { .. } => self.unpacked(|all| {
                let mut ranges = self.ranges().peekable();
                rows.iter()
                    .map(|&row| {
                        while ranges.next_if(|(other, _)| *other < row).is_some() {}
                        ranges
                            .next_if(|(other, _)| *other == row)
                            .map(|(_, range)| String::from_utf8_lossy(&all[range]).into_owned())
                    })
                    .collect()
            }),
        }
    }

    /// Numbers the different texts from 1, and puts the number of each row's text in `codes`. Zero
    /// means none.
    pub fn number(&self, codes: &mut Vec<u32>) -> Vec<String> {
        codes.clear();
        match self {
            Self::Dictionary { values, codes: packed } => {
                codes.extend(packed.iter().map(|code| code as u32));
                values.clone()
            }
            Self::Plain { present, .. } => self.unpacked(|all| {
                let mut known: HashMap<&[u8], u32> = HashMap::new();
                let mut values = Vec::new();
                codes.resize(present.len(), 0);
                for (row, range) in self.ranges() {
                    let text = &all[range];
                    codes[row] = *known.entry(text).or_insert_with(|| {
                        values.push(String::from_utf8_lossy(text).into_owned());
                        values.len() as u32
                    });
                }
                values
            }),
        }
    }

    /// Unpacks all texts, one after the other, for as long as the callback runs.
    fn unpacked<T>(&self, read: impl FnOnce(&mut [u8]) -> T) -> T {
        thread_local! {
            // One for each thread, used over and over. It is by far the largest piece of memory that a
            // search needs, and getting a new one for every block would keep all threads waiting.
            static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }
        let Self::Plain { compressed, size, .. } = self else {
            return read(&mut []);
        };
        BUFFER.with_borrow_mut(|buffer| {
            if buffer.len() < *size {
                buffer.resize(*size, 0);
            }
            let all = &mut buffer[..*size];
            lz4_flex::block::decompress_into(compressed, all).expect("was unpacked once when it was loaded");
            read(all)
        })
    }

    /// Where the text of each row is among all texts, for the rows that have one.
    fn ranges(&self) -> impl Iterator<Item = (usize, std::ops::Range<usize>)> {
        let (present, lengths) = match self {
            Self::Plain { present, lengths, .. } => (Some(present), Some(lengths)),
            Self::Dictionary { .. } => (None, None),
        };
        let mut at = 0;
        lengths
            .into_iter()
            .flat_map(Packed::iter)
            .enumerate()
            .filter_map(move |(row, length)| {
                let start = at;
                at += length as usize;
                present
                    .is_some_and(|present| present.get(row))
                    .then_some((row, start..at))
            })
    }

    pub fn write(&self, out: &mut Writer) {
        match self {
            Self::Dictionary { values, codes } => {
                out.u8(0);
                out.size(values.len());
                values.iter().for_each(|value| out.str(value));
                out.packed(codes);
            }
            Self::Plain {
                present,
                lengths,
                bloom,
                compressed,
                size,
            } => {
                out.u8(1);
                out.bitmap(present);
                out.packed(lengths);
                out.words(bloom.words());
                out.size(*size);
                out.bytes(compressed);
            }
        }
    }

    pub fn load(from: &mut Reader, len: usize) -> Result<Self, Malformed> {
        match from.u8()? {
            0 => {
                let count = from.count()?;
                let values = (0..count)
                    .map(|_| from.str().map(str::to_owned))
                    .collect::<Result<Vec<_>, _>>()?;
                let codes = from.packed()?;
                let fits = codes.len() == len && codes.iter().all(|code| code <= values.len() as u64);
                fits.then_some(Self::Dictionary { values, codes }).ok_or(Malformed)
            }
            1 => {
                let present = from.bitmap()?;
                let lengths = from.packed()?;
                let bloom = Bloom::from_words(from.words()?).ok_or(Malformed)?;
                let size = from.size()?;
                let compressed = from.bytes()?.to_vec();
                let total = lengths.iter().try_fold(0_u64, u64::checked_add);
                // LZ4 can't shrink anything to less than a 255th.
                let fits = present.len() == len
                    && lengths.len() == len
                    && total == Some(size as u64)
                    && size / 256 <= compressed.len()
                    && lz4_flex::block::decompress(&compressed, size).is_ok_and(|all| all.len() == size);
                fits.then_some(Self::Plain {
                    present,
                    lengths,
                    bloom,
                    compressed,
                    size,
                })
                .ok_or(Malformed)
            }
            _ => Err(Malformed),
        }
    }
}

/// The numbers of a field.
#[derive(Debug, PartialEq)]
pub struct Numbers {
    pub present: Bitmap,
    pub min: f64,
    pub max: f64,
    form: Form,
}

#[derive(Debug, PartialEq)]
enum Form {
    /// Whole numbers, as the distance from the smallest.
    Whole(Packed),
    Any(Vec<f64>),
}

impl Numbers {
    pub fn new(len: usize, rows: &[(usize, f64)]) -> Self {
        let min = rows.iter().map(|row| row.1).fold(f64::INFINITY, f64::min);
        let max = rows.iter().map(|row| row.1).fold(f64::NEG_INFINITY, f64::max);
        let mut present = Bitmap::none(len);
        rows.iter().for_each(|row| present.set(row.0));

        let is_whole = rows
            .iter()
            .all(|(_, number)| number.fract() == 0.0 && number.abs() <= MAX_WHOLE);
        let form = if is_whole {
            let mut distances = vec![0; len];
            rows.iter()
                .for_each(|&(row, number)| distances[row] = (number as i64 - min as i64) as u64);
            Form::Whole(Packed::new(&distances))
        } else {
            let mut all = vec![0.0; len];
            rows.iter().for_each(|&(row, number)| all[row] = number);
            Form::Any(all)
        };
        Self {
            present,
            min,
            max,
            form,
        }
    }

    /// Calls back with those of the given rows that have a number.
    pub fn for_each(&self, rows: &Bitmap, mut visit: impl FnMut(usize, f64)) {
        let wanted = |row| rows.get(row) && self.present.get(row);
        match &self.form {
            // The same loop twice, but this way the compiler makes a fast one for each form.
            Form::Whole(distances) => {
                let min = self.min as i64;
                for (row, distance) in distances.iter().enumerate().filter(|(row, _)| wanted(*row)) {
                    visit(row, (min + distance as i64) as f64);
                }
            }
            Form::Any(all) => all
                .iter()
                .enumerate()
                .filter(|(row, _)| wanted(*row))
                .for_each(|(row, n)| visit(row, *n)),
        }
    }

    /// The rows for which the comparison holds, or nothing if the smallest and largest number already
    /// rule it out.
    pub fn compare(&self, op: Op, than: f64) -> Option<Bitmap> {
        let holds = |number: f64| match op {
            Op::Eq => number == than,
            Op::Lt => number < than,
            Op::Le => number <= than,
            Op::Gt => number > than,
            Op::Ge => number >= than,
            Op::Contains => false,
        };
        let possible = match op {
            Op::Eq => self.min <= than && than <= self.max,
            Op::Lt | Op::Le => holds(self.min),
            Op::Gt | Op::Ge => holds(self.max),
            Op::Contains => false,
        };
        if !possible {
            return None;
        }
        if holds(self.min) && holds(self.max) {
            return Some(self.present.clone());
        }
        let mut found = match &self.form {
            Form::Whole(distances) => {
                let min = self.min as i64;
                Bitmap::collect(distances.iter().map(|distance| holds((min + distance as i64) as f64)))
            }
            Form::Any(all) => Bitmap::collect(all.iter().map(|&number| holds(number))),
        };
        found.and(&self.present);
        Some(found)
    }

    pub fn write(&self, out: &mut Writer) {
        out.bitmap(&self.present);
        out.f64(self.min);
        out.f64(self.max);
        match &self.form {
            Form::Whole(distances) => {
                out.u8(0);
                out.packed(distances);
            }
            Form::Any(all) => {
                out.u8(1);
                all.iter().for_each(|&number| out.f64(number));
            }
        }
    }

    pub fn load(from: &mut Reader, len: usize) -> Result<Self, Malformed> {
        let present = from.bitmap()?;
        let (min, max) = (from.f64()?, from.f64()?);
        let form = match from.u8()? {
            0 => {
                let distances = from.packed()?;
                let widest = (max - min) as u64;
                let fits = min.abs() <= MAX_WHOLE
                    && max.abs() <= MAX_WHOLE
                    && distances.len() == len
                    && distances.iter().all(|distance| distance <= widest);
                fits.then_some(Form::Whole(distances)).ok_or(Malformed)?
            }
            1 => {
                let all = (0..len).map(|_| from.f64()).collect::<Result<Vec<_>, _>>()?;
                all.iter()
                    .all(|number| number.is_finite())
                    .then_some(Form::Any(all))
                    .ok_or(Malformed)?
            }
            _ => return Err(Malformed),
        };
        (present.len() == len)
            .then_some(Self {
                present,
                min,
                max,
                form,
            })
            .ok_or(Malformed)
    }
}
