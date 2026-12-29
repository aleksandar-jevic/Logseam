//! A small summary of a column of text that can say "certainly not in here".
//!
//! It is a Bloom filter over all runs of three letters and over all whole values. A search for a
//! word that isn't in a block then never has to unpack the block.

use std::collections::HashSet;

const PROBES: u32 = 3;
const BITS_PER_KEY: usize = 10;
const MAX_BITS: usize = 1 << 19;

#[derive(Clone, Debug, PartialEq)]
pub struct Bloom {
    /// A power of two of them, so that finding a bit takes a mask and not a division.
    words: Vec<u64>,
}

impl Bloom {
    pub fn new<'a>(texts: impl Iterator<Item = &'a str>) -> Self {
        let mut keys = HashSet::new();
        for text in texts {
            keys.insert(whole(text));
            keys.extend(grams(text));
        }
        let bits = (keys.len() * BITS_PER_KEY).next_power_of_two().clamp(64, MAX_BITS);
        let mut bloom = Self {
            words: vec![0; bits / 64],
        };
        for key in keys {
            for bit in bloom.bits(key) {
                bloom.words[bit / 64] |= 1 << (bit % 64);
            }
        }
        bloom
    }

    pub fn from_words(words: Vec<u64>) -> Option<Self> {
        words.len().is_power_of_two().then_some(Self { words })
    }

    pub fn words(&self) -> &[u64] {
        &self.words
    }

    /// Could a value be exactly this?
    pub fn may_equal(&self, text: &str) -> bool {
        self.has(whole(text))
    }

    /// Could a value contain this, in upper or lower case?
    pub fn may_contain(&self, part: &str) -> bool {
        grams(part).all(|gram| self.has(gram))
    }

    fn has(&self, key: u64) -> bool {
        self.bits(key).all(|bit| self.words[bit / 64] >> (bit % 64) & 1 == 1)
    }

    fn bits(&self, key: u64) -> impl Iterator<Item = usize> + use<> {
        let mask = self.words.len() * 64 - 1;
        (0..PROBES).map(move |probe| key.rotate_left(probe * 21) as usize & mask)
    }
}

fn grams(text: &str) -> impl Iterator<Item = u64> {
    text.as_bytes().windows(3).map(|gram| {
        let [a, b, c] = [gram[0], gram[1], gram[2]].map(|byte| u64::from(byte.to_ascii_lowercase()));
        mix(a << 16 | b << 8 | c)
    })
}

fn whole(text: &str) -> u64 {
    // FNV-1a. The files depend on it, so it can't be the standard library's hasher, which may change.
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    mix(hash)
}

/// Spreads a key over all 64 bits (the last step of SplitMix64).
fn mix(key: u64) -> u64 {
    let key = (key ^ (key >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let key = (key ^ (key >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    key ^ (key >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_denies_what_is_there_and_rarely_claims_what_is_not() {
        let texts: Vec<String> = (0..2_000).map(|i| format!("Order {} paid", i * 7919)).collect();
        let bloom = Bloom::new(texts.iter().map(String::as_str));

        assert!(
            texts
                .iter()
                .all(|text| bloom.may_equal(text) && bloom.may_contain(text))
        );
        assert!(bloom.may_contain("PAID") && bloom.may_contain("ai"));
        assert!(!bloom.may_contain("refused"));
        let wrong = (0..2_000)
            .filter(|i| bloom.may_equal(&format!("Order {i} lost")))
            .count();
        assert!(wrong < 60, "{wrong} of 2000 wrong claims");
    }
}
