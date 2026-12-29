//! Writing and reading the few basic shapes that the files are made of.

use crate::bits::{Bitmap, Packed};

/// The bytes don't have the shape they should have.
#[derive(Debug, PartialEq)]
pub struct Malformed;

type Result<T> = std::result::Result<T, Malformed>;

#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    pub fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// Lengths and counts. Small ones, which most are, take one byte.
    pub fn size(&mut self, value: usize) {
        let mut rest = value as u64;
        while rest >= 0x80 {
            self.u8(rest as u8 | 0x80);
            rest >>= 7;
        }
        self.u8(rest as u8);
    }

    pub fn i64(&mut self, value: i64) {
        self.u64(value as u64);
    }

    pub fn f64(&mut self, value: f64) {
        self.u64(value.to_bits());
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        self.size(bytes.len());
        self.0.extend_from_slice(bytes);
    }

    pub fn str(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    pub fn words(&mut self, words: &[u64]) {
        self.size(words.len());
        words.iter().for_each(|&word| self.u64(word));
    }

    pub fn packed(&mut self, packed: &Packed) {
        self.u8(packed.width());
        self.size(packed.len());
        self.words(packed.words());
    }

    pub fn bitmap(&mut self, bitmap: &Bitmap) {
        self.size(bitmap.len());
        self.words(bitmap.words());
    }
}

/// Every read checks that enough bytes are left, so a damaged file is an error and never a crash.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length).ok_or(Malformed)?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Malformed)
    }

    pub fn u8(&mut self) -> Result<u8> {
        self.array::<1>().map(|[byte]| byte)
    }

    pub fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_le_bytes)
    }

    pub fn u64(&mut self) -> Result<u64> {
        self.array().map(u64::from_le_bytes)
    }

    pub fn i64(&mut self) -> Result<i64> {
        self.array().map(i64::from_le_bytes)
    }

    pub fn f64(&mut self) -> Result<f64> {
        self.u64().map(f64::from_bits)
    }

    pub fn size(&mut self) -> Result<usize> {
        let mut value = 0_u64;
        for shift in (0..63).step_by(7) {
            let byte = self.u8()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return usize::try_from(value).map_err(|_| Malformed);
            }
        }
        Err(Malformed)
    }

    /// A count of things that take at least one byte each. Without this check, a damaged count could
    /// make the caller set aside far more memory than the file could ever fill.
    pub fn count(&mut self) -> Result<usize> {
        let count = self.size()?;
        if count <= self.0.len() {
            Ok(count)
        } else {
            Err(Malformed)
        }
    }

    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let length = self.size()?;
        self.take(length)
    }

    pub fn str(&mut self) -> Result<&'a str> {
        std::str::from_utf8(self.bytes()?).map_err(|_| Malformed)
    }

    pub fn words(&mut self) -> Result<Vec<u64>> {
        let length = self.count()?;
        (0..length).map(|_| self.u64()).collect()
    }

    pub fn packed(&mut self) -> Result<Packed> {
        let width = self.u8()?;
        let length = self.size()?;
        Packed::from_parts(width, length, self.words()?).ok_or(Malformed)
    }

    pub fn bitmap(&mut self) -> Result<Bitmap> {
        let length = self.size()?;
        Bitmap::from_parts(length, self.words()?).ok_or(Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_survive() {
        for size in [0, 1, 127, 128, 300, 1 << 20, usize::MAX >> 1] {
            let mut writer = Writer::default();
            writer.size(size);
            assert_eq!(Reader(&writer.0).size(), Ok(size));
        }
    }

    #[test]
    fn a_count_beyond_the_end_is_refused() {
        let mut writer = Writer::default();
        writer.size(1 << 40);
        assert_eq!(Reader(&writer.0).words(), Err(Malformed));
        assert_eq!(Reader(&writer.0).str(), Err(Malformed));
    }
}
