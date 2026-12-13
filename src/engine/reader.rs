//! A little-endian cursor over an engine message body.

use anyhow::{bail, Result};

pub(crate) struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

macro_rules! read_le {
    ($($name:ident: $t:ty),*) => {$(
        pub(crate) fn $name(&mut self) -> Result<$t> {
            Ok(<$t>::from_le_bytes(self.take::<{ std::mem::size_of::<$t>() }>()?))
        }
    )*};
}

impl<'a> Reader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader { buf, pos: 0 }
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let Some(bytes) = self.buf.get(self.pos..self.pos + N) else {
            bail!(
                "message truncated: need {N} bytes at offset {} of {}",
                self.pos,
                self.buf.len()
            );
        };
        self.pos += N;
        Ok(bytes.try_into().expect("slice has length N"))
    }

    read_le!(u8: u8, u16: u16, u32: u32, u64: u64);

    /// A `u32` element count, sanity-checked against the bytes left so a
    /// corrupt count cannot make the caller allocate wildly.
    pub(crate) fn count(&mut self, min_item_size: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        self.check_count(n, min_item_size)
    }

    /// A `u8` element count, checked like [`Reader::count`].
    pub(crate) fn count8(&mut self, min_item_size: usize) -> Result<usize> {
        let n = self.u8()? as usize;
        self.check_count(n, min_item_size)
    }

    fn check_count(&self, n: usize, min_item_size: usize) -> Result<usize> {
        let left = self.buf.len() - self.pos;
        if n.saturating_mul(min_item_size) > left {
            bail!("count {n} needs more than the {left} bytes left");
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_little_endian_and_reports_truncation() {
        let mut r = Reader::new(&[1, 2, 0, 3, 0, 0, 0, 9]);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u16().unwrap(), 2);
        assert_eq!(r.u32().unwrap(), 3);
        assert!(r.u16().is_err());
        assert_eq!(r.u8().unwrap(), 9);
        assert!(r.u8().is_err());
    }

    #[test]
    fn rejects_counts_larger_than_the_buffer() {
        let mut r = Reader::new(&[200, 0, 0, 0, 1, 2]);
        assert!(r.count(1).is_err());
        let mut r = Reader::new(&[2, 0, 0, 0, 1, 2]);
        assert_eq!(r.count(1).unwrap(), 2);
    }
}
