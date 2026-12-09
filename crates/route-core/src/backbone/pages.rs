//! Fixed-size pages let the WASM allocator reuse memory released by endpoint tiles.
//! Reading a packed integer may cross a page boundary.

use std::{
    io::{self, Write},
    ops::Range,
};

pub const PAGE_SIZE: usize = 256 * 1024;

#[derive(Default)]
pub struct HeaderPages {
    pages: Vec<Vec<u8>>,
    len: usize,
}

impl HeaderPages {
    pub fn append(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.len.is_multiple_of(PAGE_SIZE) {
                self.pages.push(Vec::with_capacity(PAGE_SIZE));
            }
            let page = self.pages.last_mut().unwrap();
            let count = bytes.len().min(PAGE_SIZE - page.len());
            page.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            self.len += count;
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

pub(super) enum IndexData {
    Single(Vec<u8>),
    Paged(HeaderPages),
}

impl IndexData {
    pub fn len(&self) -> usize {
        match self {
            Self::Single(data) => data.len(),
            Self::Paged(data) => data.len,
        }
    }
    pub fn range(&self, range: Range<usize>) -> Vec<u8> {
        match self {
            Self::Single(bytes) => bytes[range].to_vec(),
            Self::Paged(pages) => range
                .map(|i| pages.pages[i / PAGE_SIZE][i % PAGE_SIZE])
                .collect(),
        }
    }
    pub fn write(&self, writer: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Single(bytes) => writer.write_all(bytes),
            Self::Paged(pages) => pages
                .pages
                .iter()
                .try_for_each(|chunk| writer.write_all(chunk)),
        }
    }
}

pub(super) trait Packed {
    fn word<const N: usize>(&self, offset: usize) -> [u8; N];
}

impl Packed for [u8] {
    #[inline]
    fn word<const N: usize>(&self, offset: usize) -> [u8; N] {
        self[offset..offset + N].try_into().unwrap()
    }
}

impl Packed for IndexData {
    #[inline]
    fn word<const N: usize>(&self, offset: usize) -> [u8; N] {
        match self {
            Self::Single(bytes) => bytes.as_slice().word(offset),
            Self::Paged(pages) => {
                let page = &pages.pages[offset / PAGE_SIZE];
                let start = offset % PAGE_SIZE;
                if start + N <= page.len() {
                    return page.as_slice().word(start);
                }
                let mut word = [0; N];
                let tail = &page[start..];
                word[..tail.len()].copy_from_slice(tail);
                word[tail.len()..]
                    .copy_from_slice(&pages.pages[offset / PAGE_SIZE + 1][..N - tail.len()]);
                word
            }
        }
    }
}
