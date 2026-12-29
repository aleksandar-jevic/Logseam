//! Numbers and yes/no answers, packed into as few bits as they need.

use std::iter::successors;
use std::num::NonZero;

const WORD: usize = 64;

/// Numbers that all take the same number of bits, just enough for the largest.
#[derive(Clone, Debug, PartialEq)]
pub struct Packed {
    width: u8,
    len: usize,
    words: Vec<u64>,
}

impl Packed {
    pub fn new(values: &[u64]) -> Self {
        let largest = values.iter().copied().max().unwrap_or(0);
        let width = WORD - largest.leading_zeros() as usize;
        let mut words = vec![0; (values.len() * width).div_ceil(WORD)];
        if width > 0 {
            for (i, &value) in values.iter().enumerate() {
                let (word, shift) = (i * width / WORD, i * width % WORD);
                words[word] |= value << shift;
                if shift + width > WORD {
                    words[word + 1] |= value >> (WORD - shift);
                }
            }
        }
        Self {
            width: width as u8,
            len: values.len(),
            words,
        }
    }

    pub fn from_parts(width: u8, len: usize, words: Vec<u64>) -> Option<Self> {
        let bits = len.checked_mul(usize::from(width))?;
        (usize::from(width) <= WORD && words.len() == bits.div_ceil(WORD)).then_some(Self { width, len, words })
    }

    pub fn width(&self) -> u8 {
        self.width
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn words(&self) -> &[u64] {
        &self.words
    }

    pub fn iter(&self) -> impl Iterator<Item = u64> {
        let width = usize::from(self.width);
        let mask = if width == 0 { 0 } else { u64::MAX >> (WORD - width) };
        let mut at = 0;
        (0..self.len).map(move |_| {
            if width == 0 {
                return 0;
            }
            let (word, shift) = (at / WORD, at % WORD);
            at += width;
            let mut value = self.words[word] >> shift;
            if shift + width > WORD {
                value |= self.words[word + 1] << (WORD - shift);
            }
            value & mask
        })
    }
}

/// One bit for every row of a block.
#[derive(Clone, Debug, PartialEq)]
pub struct Bitmap {
    len: usize,
    /// Bits past the end are always zero.
    words: Vec<u64>,
}

impl Bitmap {
    pub fn none(len: usize) -> Self {
        Self {
            len,
            words: vec![0; len.div_ceil(WORD)],
        }
    }

    pub fn all(len: usize) -> Self {
        let mut all = Self {
            len,
            words: vec![u64::MAX; len.div_ceil(WORD)],
        };
        all.clear_past_end();
        all
    }

    /// Asks for every row in turn. Building whole words lets the compiler do many rows at once.
    pub fn collect(rows: impl IntoIterator<Item = bool>) -> Self {
        let mut words = Vec::new();
        let (mut len, mut word) = (0, 0);
        for row in rows {
            word |= u64::from(row) << (len % WORD);
            len += 1;
            if len % WORD == 0 {
                words.push(word);
                word = 0;
            }
        }
        if len % WORD != 0 {
            words.push(word);
        }
        Self { len, words }
    }

    pub fn from_parts(len: usize, words: Vec<u64>) -> Option<Self> {
        let map = Self { len, words };
        let is_clean = |map: &Self| {
            let mut cleared = map.clone();
            cleared.clear_past_end();
            cleared == *map
        };
        (map.words.len() == len.div_ceil(WORD) && is_clean(&map)).then_some(map)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn words(&self) -> &[u64] {
        &self.words
    }

    pub fn get(&self, row: usize) -> bool {
        self.words[row / WORD] >> (row % WORD) & 1 == 1
    }

    pub fn set(&mut self, row: usize) {
        debug_assert!(row < self.len);
        self.words[row / WORD] |= 1 << (row % WORD);
    }

    pub fn count(&self) -> usize {
        self.words.iter().map(|word| word.count_ones() as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&word| word == 0)
    }

    pub fn and(&mut self, other: &Self) {
        self.words.iter_mut().zip(&other.words).for_each(|(a, b)| *a &= b);
    }

    pub fn or(&mut self, other: &Self) {
        self.words.iter_mut().zip(&other.words).for_each(|(a, b)| *a |= b);
    }

    pub fn not(mut self) -> Self {
        self.words.iter_mut().for_each(|word| *word = !*word);
        self.clear_past_end();
        self
    }

    /// The rows that are set, in order.
    pub fn rows(&self) -> impl Iterator<Item = usize> {
        self.words.iter().enumerate().flat_map(|(i, &word)| {
            // Takes away the lowest bit until none are left.
            successors(NonZero::new(word), |rest| NonZero::new(rest.get() & (rest.get() - 1)))
                .map(move |rest| i * WORD + rest.trailing_zeros() as usize)
        })
    }

    /// The rows that are set, last first.
    pub fn rows_from_end(&self) -> impl Iterator<Item = usize> {
        self.words.iter().enumerate().rev().flat_map(|(i, &word)| {
            successors(NonZero::new(word), |rest| {
                NonZero::new(rest.get() & !(1 << rest.ilog2()))
            })
            .map(move |rest| i * WORD + rest.ilog2() as usize)
        })
    }

    fn clear_past_end(&mut self) {
        if let Some(last) = self.words.last_mut()
            && !self.len.is_multiple_of(WORD)
        {
            *last &= u64::MAX >> (WORD - self.len % WORD);
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn packed_numbers_survive(width in 0_u32..=64, raw in prop::collection::vec(any::<u64>(), 0..200)) {
            let values: Vec<u64> = raw.iter().map(|value| value.checked_shr(64 - width).unwrap_or(0)).collect();
            let packed = Packed::new(&values);
            prop_assert_eq!(packed.iter().collect::<Vec<_>>(), values);
            prop_assert!(u32::from(packed.width()) <= width);
        }

        #[test]
        fn a_bitmap_is_a_list_of_answers(rows in prop::collection::vec(any::<bool>(), 0..200)) {
            let map = Bitmap::collect(rows.iter().copied());
            let expected: Vec<usize> = (0..rows.len()).filter(|&row| rows[row]).collect();
            prop_assert_eq!(map.rows().collect::<Vec<_>>(), expected.clone());
            prop_assert_eq!(map.rows_from_end().collect::<Vec<_>>(), expected.iter().rev().copied().collect::<Vec<_>>());
            prop_assert_eq!(map.count(), expected.len());
            prop_assert_eq!(map.clone().not().count(), rows.len() - expected.len());
            prop_assert!((0..rows.len()).all(|row| map.get(row) == rows[row]));
        }
    }
}
