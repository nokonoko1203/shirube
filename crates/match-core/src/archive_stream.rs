//! Feed an OMG LZ4 block to serde without retaining the expanded JSON.
//! Match offsets are 16-bit, so the previous 64 KiB suffice for backreferences.

use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use std::{
    fmt,
    io::{self, ErrorKind, Read},
    marker::PhantomData,
};
use transport_ir::{Edge, Node, Original, Transport};

const WINDOW: usize = 1 << 16;

enum Run {
    Token,
    Literals { remaining: usize, match_code: u8 },
    Match { remaining: usize, offset: usize },
    End,
}

struct Block<'a> {
    input: &'a [u8],
    history: Vec<u8>,
    produced: usize,
    expected: usize,
    run: Run,
}

fn malformed() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "malformed compressed OMG transport")
}

impl Block<'_> {
    fn byte(&mut self) -> io::Result<u8> {
        let (first, rest) = self.input.split_first().ok_or_else(malformed)?;
        self.input = rest;
        Ok(*first)
    }
    fn length(&mut self, nibble: u8) -> io::Result<usize> {
        let mut len = usize::from(nibble);
        if nibble == 15 {
            loop {
                let extra = self.byte()?;
                len = len.checked_add(usize::from(extra)).ok_or_else(malformed)?;
                if extra != 255 {
                    break;
                }
            }
        }
        Ok(len)
    }
}

impl Read for Block<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let mut written = 0;
        while written < output.len() {
            let index = self.produced % WINDOW;
            let capacity = (WINDOW - index).min(output.len() - written);
            let n = match self.run {
                Run::Token => {
                    let token = self.byte()?;
                    let remaining = self.length(token >> 4)?;
                    self.run = Run::Literals {
                        remaining,
                        match_code: token & 15,
                    };
                    continue;
                }
                Run::Literals {
                    remaining: 0,
                    match_code,
                } => {
                    if self.input.is_empty() {
                        if self.produced != self.expected {
                            return Err(malformed());
                        }
                        self.run = Run::End;
                    } else {
                        let offset = usize::from(u16::from_le_bytes([self.byte()?, self.byte()?]));
                        if offset == 0 || offset > self.produced {
                            return Err(malformed());
                        }
                        let remaining = self
                            .length(match_code)?
                            .checked_add(4)
                            .ok_or_else(malformed)?;
                        self.run = Run::Match { remaining, offset };
                    }
                    continue;
                }
                Run::Literals {
                    remaining,
                    match_code,
                } => {
                    let n = remaining.min(capacity);
                    let (literal, rest) = self.input.split_at_checked(n).ok_or_else(malformed)?;
                    self.input = rest;
                    self.history[index..index + n].copy_from_slice(literal);
                    self.run = Run::Literals {
                        remaining: remaining - n,
                        match_code,
                    };
                    n
                }
                Run::Match { remaining, offset } => {
                    let source = (self.produced - offset) % WINDOW;
                    let n = remaining.min(capacity).min(WINDOW - source).min(offset);
                    self.history.copy_within(source..source + n, index);
                    self.run = if n == remaining {
                        Run::Token
                    } else {
                        Run::Match {
                            remaining: remaining - n,
                            offset,
                        }
                    };
                    n
                }
                Run::End => break,
            };
            self.produced = self
                .produced
                .checked_add(n)
                .filter(|&n| n <= self.expected)
                .ok_or_else(malformed)?;
            output[written..written + n].copy_from_slice(&self.history[index..index + n]);
            written += n;
        }
        Ok(written)
    }
}

struct ExpectedTransport {
    nodes: usize,
    edges: usize,
}

const FIELDS: &[&str] = &["release_id", "nodes", "originals", "edges", "restrictions"];

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum Field {
    ReleaseId,
    Nodes,
    Originals,
    Edges,
    Restrictions,
    #[serde(other)]
    Unknown,
}

impl<'de> DeserializeSeed<'de> for ExpectedTransport {
    type Value = Transport;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Transport, D::Error> {
        deserializer.deserialize_struct("Transport", FIELDS, self)
    }
}

impl<'de> Visitor<'de> for ExpectedTransport {
    type Value = Transport;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a road transport graph")
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Transport, S::Error> {
        Ok(Transport {
            release_id: seq
                .next_element()?
                .ok_or_else(|| S::Error::invalid_length(0, &self))?,
            nodes: seq
                .next_element_seed(reserve(self.nodes))?
                .ok_or_else(|| S::Error::invalid_length(1, &self))?,
            originals: seq
                .next_element_seed(reserve(self.edges))?
                .ok_or_else(|| S::Error::invalid_length(2, &self))?,
            edges: seq
                .next_element_seed(reserve_edges(self.edges))?
                .ok_or_else(|| S::Error::invalid_length(3, &self))?,
            restrictions: seq
                .next_element()?
                .ok_or_else(|| S::Error::invalid_length(4, &self))?,
        })
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Transport, M::Error> {
        let mut release_id = None;
        let mut nodes = None;
        let mut originals = None;
        let mut edges = None;
        let mut restrictions = None;
        while let Some(field) = map.next_key()? {
            match field {
                Field::ReleaseId if release_id.is_none() => release_id = Some(map.next_value()?),
                Field::Nodes if nodes.is_none() => {
                    nodes = Some(map.next_value_seed(reserve::<Node>(self.nodes))?);
                }
                Field::Originals if originals.is_none() => {
                    originals = Some(map.next_value_seed(reserve::<Original>(self.edges))?);
                }
                Field::Edges if edges.is_none() => {
                    edges = Some(map.next_value_seed(reserve_edges(self.edges))?);
                }
                Field::Restrictions if restrictions.is_none() => {
                    restrictions = Some(map.next_value()?)
                }
                Field::Unknown => {
                    map.next_value::<IgnoredAny>()?;
                }
                Field::ReleaseId => return Err(M::Error::duplicate_field("release_id")),
                Field::Nodes => return Err(M::Error::duplicate_field("nodes")),
                Field::Originals => return Err(M::Error::duplicate_field("originals")),
                Field::Edges => return Err(M::Error::duplicate_field("edges")),
                Field::Restrictions => return Err(M::Error::duplicate_field("restrictions")),
            }
        }
        Ok(Transport {
            release_id: release_id.ok_or_else(|| M::Error::missing_field("release_id"))?,
            nodes: nodes.ok_or_else(|| M::Error::missing_field("nodes"))?,
            originals: originals.ok_or_else(|| M::Error::missing_field("originals"))?,
            edges: edges.ok_or_else(|| M::Error::missing_field("edges"))?,
            restrictions: restrictions.ok_or_else(|| M::Error::missing_field("restrictions"))?,
        })
    }
}

struct ReservedList<T, Normalize> {
    capacity: usize,
    normalize: Normalize,
    item: PhantomData<T>,
}

impl<T, Normalize> ReservedList<T, Normalize> {
    fn new(capacity: usize, normalize: Normalize) -> Self {
        Self {
            capacity,
            normalize,
            item: PhantomData,
        }
    }
}

fn reserve<T>(capacity: usize) -> ReservedList<T, impl FnMut(&mut T)> {
    ReservedList::new(capacity, |_: &mut T| {})
}

#[cfg(target_arch = "wasm32")]
fn reserve_edges(capacity: usize) -> ReservedList<Edge, impl FnMut(&mut Edge)> {
    let mut pool = transport_ir::AttributePool::default();
    ReservedList::new(capacity, move |edge: &mut Edge| pool.share(edge))
}

#[cfg(not(target_arch = "wasm32"))]
fn reserve_edges(capacity: usize) -> ReservedList<Edge, impl FnMut(&mut Edge)> {
    reserve(capacity)
}

impl<'de, T: Deserialize<'de>, Normalize: FnMut(&mut T)> DeserializeSeed<'de>
    for ReservedList<T, Normalize>
{
    type Value = Vec<T>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Vec<T>, D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, T: Deserialize<'de>, Normalize: FnMut(&mut T)> Visitor<'de>
    for ReservedList<T, Normalize>
{
    type Value = Vec<T>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a road transport table")
    }

    fn visit_seq<S: SeqAccess<'de>>(mut self, mut seq: S) -> Result<Vec<T>, S::Error> {
        let mut items = Vec::new();
        items
            .try_reserve_exact(self.capacity)
            .map_err(S::Error::custom)?;
        while let Some(mut item) = seq.next_element()? {
            (self.normalize)(&mut item);
            items.push(item);
        }
        Ok(items)
    }
}

pub(super) fn decode(
    bytes: &[u8],
    expected: usize,
    nodes: usize,
    edges: usize,
) -> io::Result<Transport> {
    let stream = Block {
        input: bytes,
        history: vec![0; WINDOW],
        produced: 0,
        expected,
        run: Run::Token,
    };
    let mut deserializer =
        serde_json::Deserializer::from_reader(io::BufReader::with_capacity(WINDOW, stream));
    let graph = ExpectedTransport { nodes, edges }.deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(graph)
}
