// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The last megabytes of output, addressed by the offset of every byte, and the sizes that the
//! terminal had at those offsets.

use kr_wire::TermSize;
use std::collections::VecDeque;

/// Room for a shell that does little.
const START: usize = 64 * 1024;
/// How much output the holder keeps at most.
pub const KEEP: usize = 4 * 1024 * 1024;

pub struct Ring {
    bytes: VecDeque<u8>,
    /// The offset of `bytes[0]`.
    first: u64,
    keep: usize,
    /// From which offset on the terminal had which size. The first one starts at or before `first`.
    sizes: VecDeque<(u64, TermSize)>,
}

impl Ring {
    pub fn new(size: TermSize, keep: usize) -> Ring {
        let bytes = VecDeque::with_capacity(START.min(keep));
        Ring { bytes, first: 0, keep, sizes: VecDeque::from([(0, size)]) }
    }

    pub fn first(&self) -> u64 {
        self.first
    }

    /// The offset that the next byte of output gets.
    pub fn next(&self) -> u64 {
        self.first + self.bytes.len() as u64
    }

    pub fn push(&mut self, output: &[u8]) {
        let next = self.next() + output.len() as u64;
        let drop = (self.bytes.len() + output.len()).saturating_sub(self.keep);
        self.bytes.drain(..drop.min(self.bytes.len()));
        self.bytes.extend(&output[output.len().saturating_sub(self.keep)..]);
        self.first = next - self.bytes.len() as u64;
        while self.sizes.len() > 1 && self.sizes[1].0 <= self.first {
            self.sizes.pop_front();
        }
    }

    pub fn resize(&mut self, size: TermSize) {
        let next = self.next();
        match self.sizes.back_mut() {
            Some(last) if last.0 == next => last.1 = size,
            _ => self.sizes.push_back((next, size)),
        }
        // Somebody who drags a window's corner must not grow this for ever.
        while self.sizes.len() > 256 {
            self.sizes.pop_front();
        }
    }

    pub fn size_at(&self, offset: u64) -> TermSize {
        let at = self.sizes.iter().rev().find(|change| change.0 <= offset);
        at.or(self.sizes.front()).map(|change| change.1).unwrap_or_default()
    }

    /// The bytes from `offset` on, at most `max` of them and only as far as the size stays the same.
    /// `offset` must be in the ring or be the next one.
    pub fn read(&self, offset: u64, max: usize) -> (&[u8], &[u8]) {
        let change = self.sizes.iter().map(|change| change.0).find(|&at| at > offset);
        let end = change.unwrap_or(u64::MAX).min(self.next()).min(offset + max as u64);
        let from = (offset - self.first) as usize;
        let to = (end - self.first) as usize;
        let (a, b) = self.bytes.as_slices();
        let cut = |part: &'_ [u8], start: usize| {
            from.saturating_sub(start).min(part.len())..to.saturating_sub(start).min(part.len())
        };
        (&a[cut(a, 0)], &b[cut(b, a.len())])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(cols: u16) -> TermSize {
        TermSize { cols, rows: 24 }
    }

    fn read(ring: &Ring, offset: u64) -> Vec<u8> {
        let (a, b) = ring.read(offset, 1000);
        [a, b].concat()
    }

    #[test]
    fn forgets_the_oldest_and_keeps_offsets_and_sizes() {
        let mut ring = Ring::new(size(80), 8);
        ring.push(b"abcde");
        ring.resize(size(40));
        ring.push(b"fghij");
        assert_eq!((ring.first(), ring.next()), (2, 10));
        // The read stops where the size changes.
        assert_eq!(read(&ring, 2), b"cde");
        assert_eq!(ring.size_at(2), size(80));
        assert_eq!(read(&ring, 5), b"fghij");
        assert_eq!(ring.size_at(5), size(40));
        ring.push(b"0123456789");
        assert_eq!((ring.first(), ring.next()), (12, 20));
        assert_eq!(read(&ring, 12), b"23456789");
        assert_eq!(ring.size_at(12), size(40));
        assert_eq!(read(&ring, 20), b"");
    }
}
