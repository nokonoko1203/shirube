//! Read-only routing topology followed by range-addressable geometry blocks.

mod geometry;
mod pages;
pub use pages::HeaderPages;
use pages::{IndexData, Packed};
mod search;

pub use geometry::{BackboneGeometry, BackboneRoute, BlockRange, GeometryWriter};
pub use search::BackbonePath;

use std::{error::Error, fmt, ops::Range};

use transport_ir::Coord;

const MAGIC: &[u8; 8] = b"SHIRORG2";
pub const PREFIX_LEN: usize = 44;
pub const BLOCK_SIZE: usize = 64 * 1024;
pub const REVERSED: u32 = 1 << 23;
pub const UNKNOWN: u32 = 1 << 22;
pub const SHAPE_MASK: u32 = UNKNOWN - 1;
const IDX: usize = 3;
const PORT: usize = 8 + IDX;
const BASE: usize = 3 * IDX + 8;
const SHORTCUT: usize = 4 * IDX + 4;
const INDEX_LIMIT: usize = (1 << 24) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackboneError(pub &'static str);

const INVALID_INDEX: BackboneError = BackboneError("invalid route backbone index");

impl fmt::Display for BackboneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl Error for BackboneError {}

/// Arcs before `base_count` contain a geometry reference. Subsequent arcs use
/// their two child arcs and are excluded from shortest-path searches.
#[derive(Clone, Copy, Debug)]
pub struct Arc {
    pub from: u32,
    pub to: u32,
    pub seconds: f32,
    pub detail: ArcDetail,
}

#[derive(Clone, Copy, Debug)]
pub enum ArcDetail {
    Base { meters: f32, shape: u32 },
    Shortcut { left: u32, right: u32 },
}

pub struct Backbone {
    bytes: IndexData,
    points: Range<usize>,
    arcs: Range<usize>,
    outgoing: Range<usize>,
    incoming: Range<usize>,
    out_arcs: Range<usize>,
    in_arcs: Range<usize>,
    ports: Range<usize>,
    shapes: Range<usize>,
    blocks: Range<usize>,
    release: String,
    base_count: u32,
    arc_count: usize,
    node_count: usize,
    block_count: usize,
    geometry_size: usize,
    distance_scale: f64,
}

#[inline]
fn read_index(bytes: &(impl Packed + ?Sized), offset: usize) -> u32 {
    let [low, mid, high] = bytes.word(offset);
    u32::from_le_bytes([low, mid, high, 0])
}

fn put_index(bytes: &mut Vec<u8>, value: u32) {
    assert!(value as usize <= INDEX_LIMIT);
    bytes.extend_from_slice(&value.to_le_bytes()[..IDX]);
}

#[inline]
fn read_u32(bytes: &(impl Packed + ?Sized), offset: usize) -> u32 {
    u32::from_le_bytes(bytes.word(offset))
}

#[inline]
fn read_u64(bytes: &(impl Packed + ?Sized), offset: usize) -> u64 {
    u64::from_le_bytes(bytes.word(offset))
}

fn put_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

pub fn quantize(point: Coord) -> [i32; 2] {
    point.map(|degrees| (degrees * 1_000_000.0).round() as i32)
}

pub fn connector_key(id: &str) -> u64 {
    id.bytes().fold(14695981039346656037, |value, byte| {
        (value ^ u64::from(byte)).wrapping_mul(1099511628211)
    })
}

fn uuid_bytes(text: &str) -> Option<[u8; 16]> {
    let bytes = text.as_bytes();
    if bytes.len() != 36 || [8, 13, 18, 23].iter().any(|&index| bytes[index] != b'-') {
        return None;
    }
    let hex = |byte| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut index = 0;
    let mut output = [0; 16];
    for value in &mut output {
        if bytes[index] == b'-' {
            index += 1;
        }
        *value = hex(bytes[index])? * 16 + hex(bytes[index + 1])?;
        index += 2;
    }
    Some(output)
}

impl Backbone {
    pub fn header_len(prefix: &[u8]) -> Result<usize, BackboneError> {
        if prefix.len() < PREFIX_LEN || &prefix[..8] != MAGIC {
            return Err(BackboneError("invalid route backbone header"));
        }
        let length = read_u32(prefix, 8) as usize;
        if !(PREFIX_LEN..=64 * 1024 * 1024).contains(&length) {
            return Err(BackboneError("invalid route backbone header length"));
        }
        Ok(length)
    }

    pub fn open(bytes: Vec<u8>) -> Result<Self, BackboneError> {
        Self::from_index(IndexData::Single(bytes))
    }

    pub fn open_pages(pages: HeaderPages) -> Result<Self, BackboneError> {
        Self::from_index(IndexData::Paged(pages))
    }

    fn from_index(bytes: IndexData) -> Result<Self, BackboneError> {
        if bytes.len() < PREFIX_LEN
            || Self::header_len(&bytes.word::<PREFIX_LEN>(0))? != bytes.len()
        {
            return Err(BackboneError("incomplete route backbone header"));
        }
        let node_count = read_u32(&bytes, 12) as usize;
        let arc_count = read_u32(&bytes, 16) as usize;
        let base_count = read_u32(&bytes, 20);
        let port_count = read_u32(&bytes, 24) as usize;
        let shape_count = read_u32(&bytes, 28) as usize;
        let block_count = read_u32(&bytes, 32) as usize;
        let distance_scale = f64::from(f32::from_bits(read_u32(&bytes, 36)));
        let release_len = read_u32(&bytes, 40) as usize;
        let mut cursor = PREFIX_LEN;
        let mut section = |count: usize, width: usize| {
            let end = cursor.checked_add(count.checked_mul(width)?)?;
            let start = std::mem::replace(&mut cursor, end);
            (end <= bytes.len()).then_some(start..end)
        };
        let malformed = BackboneError("route backbone tables exceed header size");
        if base_count as usize > arc_count
            || arc_count > INDEX_LIMIT
            || node_count > INDEX_LIMIT
            || shape_count > SHAPE_MASK as usize + 1
        {
            return Err(malformed);
        }
        let points = section(node_count, 8).ok_or(malformed)?;
        let arc_bytes = base_count as usize * BASE + (arc_count - base_count as usize) * SHORTCUT;
        let arcs = section(arc_bytes, 1).ok_or(malformed)?;
        let outgoing = section(node_count + 1, IDX).ok_or(malformed)?;
        let incoming = section(node_count + 1, IDX).ok_or(malformed)?;
        let out_arcs = section(arc_count, IDX).ok_or(malformed)?;
        let in_arcs = section(arc_count, IDX).ok_or(malformed)?;
        let ports = section(port_count, PORT).ok_or(malformed)?;
        let shapes = section(shape_count.checked_add(1).ok_or(malformed)?, 4).ok_or(malformed)?;
        let blocks = section(block_count.checked_add(1).ok_or(malformed)?, 8).ok_or(malformed)?;
        let release = section(release_len, 1).ok_or(malformed)?;
        let release = String::from_utf8(bytes.range(release)).map_err(|_| malformed)?;
        if release.is_empty()
            || cursor != bytes.len()
            || !distance_scale.is_finite()
            || distance_scale < 0.0
        {
            return Err(malformed);
        }
        let geometry_size = read_u32(&bytes, shapes.end - 4) as usize;
        if read_u32(&bytes, shapes.start) != 0 || geometry_size.div_ceil(BLOCK_SIZE) != block_count
        {
            return Err(INVALID_INDEX);
        }
        for offsets in [&outgoing, &incoming] {
            if read_index(&bytes, offsets.start) != 0
                || read_index(&bytes, offsets.end - IDX) as usize != arc_count
            {
                return Err(INVALID_INDEX);
            }
        }
        let archive = Self {
            bytes,
            points,
            arcs,
            outgoing,
            incoming,
            out_arcs,
            in_arcs,
            ports,
            shapes,
            blocks,
            base_count,
            arc_count,
            node_count,
            block_count,
            geometry_size,
            distance_scale,
            release,
        };
        archive.validate_blocks()?;
        Ok(archive)
    }

    fn validate_blocks(&self) -> Result<(), BackboneError> {
        let mut block_end = self.bytes.len() as u64;
        for index in 0..=self.block_count {
            let next = read_u64(&self.bytes, self.blocks.start + index * 8);
            if index == 0 && next != block_end
                || index > 0
                    && !(1..=(BLOCK_SIZE + 512) as u64).contains(&next.saturating_sub(block_end))
            {
                return Err(INVALID_INDEX);
            }
            block_end = next;
        }
        Ok(())
    }

    /// Scan the complete index before publishing an archive.
    pub fn validate(&self) -> Result<(), BackboneError> {
        for id in 0..self.arc_count as u32 {
            let arc = self.arc(id)?;
            if let ArcDetail::Shortcut { left, right } = arc.detail {
                self.validate_shortcut(arc, left, right)?;
            }
        }
        for forward in [true, false] {
            for node in 0..self.node_count as u32 {
                for arc in self.adjacent(node, forward)? {
                    arc?;
                }
            }
        }
        let mut previous = None;
        for slot in self.ports.clone().step_by(PORT) {
            let key = read_u64(&self.bytes, slot);
            if previous.is_some_and(|other| other >= key)
                || read_index(&self.bytes, slot + 8) as usize >= self.node_count
            {
                return Err(INVALID_INDEX);
            }
            previous = Some(key);
        }
        for index in 0..self.shape_count() as u32 {
            self.shape_range(index)?;
        }
        Ok(())
    }

    pub fn write_header(&self, writer: &mut impl std::io::Write) -> std::io::Result<()> {
        self.bytes.write(writer)
    }

    pub fn release_id(&self) -> &str {
        &self.release
    }

    pub fn connector(&self, id: &str) -> Option<u32> {
        lookup(&self.bytes, self.ports.clone(), id)
    }

    pub fn connector_range(prefix: &[u8]) -> Result<(usize, usize), BackboneError> {
        let header = Self::header_len(prefix)?;
        let nodes = read_u32(prefix, 12) as u64;
        let arcs = read_u32(prefix, 16) as u64;
        let base = u64::from(read_u32(prefix, 20));
        let arc_bytes = base * BASE as u64
            + arcs
                .checked_sub(base)
                .ok_or(BackboneError("invalid route backbone arc count"))?
                * SHORTCUT as u64;
        let offset =
            PREFIX_LEN as u64 + nodes * 8 + arc_bytes + 2 * (nodes + 1 + arcs) * IDX as u64;
        let len = u64::from(read_u32(prefix, 24)) * PORT as u64;
        if offset + len > header as u64 {
            return Err(BackboneError("invalid route backbone connector index"));
        }
        Ok((offset as usize, len as usize))
    }

    fn arc(&self, id: u32) -> Result<Arc, BackboneError> {
        if id as usize >= self.arc_count {
            return Err(INVALID_INDEX);
        }
        let base = id < self.base_count;
        let offset = self.arcs.start
            + if base {
                id as usize * BASE
            } else {
                self.base_count as usize * BASE + (id - self.base_count) as usize * SHORTCUT
            };
        let detail = offset + 2 * IDX + 4;
        let arc = Arc {
            from: read_index(&self.bytes, offset),
            to: read_index(&self.bytes, offset + IDX),
            seconds: f32::from_bits(read_u32(&self.bytes, offset + 2 * IDX)),
            detail: if base {
                ArcDetail::Base {
                    meters: f32::from_bits(read_u32(&self.bytes, detail)),
                    shape: read_index(&self.bytes, detail + 4),
                }
            } else {
                ArcDetail::Shortcut {
                    left: read_index(&self.bytes, detail),
                    right: read_index(&self.bytes, detail + IDX),
                }
            },
        };
        if arc.from as usize >= self.node_count
            || arc.to as usize >= self.node_count
            || !arc.seconds.is_finite()
            || arc.seconds < 0.0
        {
            return Err(INVALID_INDEX);
        }
        match arc.detail {
            ArcDetail::Base { meters, shape }
                if (shape & SHAPE_MASK) as usize >= self.shape_count()
                    || !meters.is_finite()
                    || meters <= 0.0 =>
            {
                Err(INVALID_INDEX)
            }
            ArcDetail::Shortcut { left, right } if left >= id || right >= id => Err(INVALID_INDEX),
            _ => Ok(arc),
        }
    }

    fn validate_shortcut(&self, arc: Arc, left: u32, right: u32) -> Result<(), BackboneError> {
        let first = self.arc(left)?;
        let second = self.arc(right)?;
        if first.from != arc.from
            || second.to != arc.to
            || first.to != second.from
            || first.to >= arc.from.min(arc.to)
        {
            return Err(INVALID_INDEX);
        }
        Ok(())
    }

    fn adjacent(
        &self,
        node: u32,
        forward: bool,
    ) -> Result<impl Iterator<Item = Result<(u32, Arc), BackboneError>> + '_, BackboneError> {
        if node as usize >= self.node_count {
            return Err(INVALID_INDEX);
        }
        let (offsets, arcs) = if forward {
            (&self.outgoing, &self.out_arcs)
        } else {
            (&self.incoming, &self.in_arcs)
        };
        let offset = offsets.start + node as usize * IDX;
        let start = read_index(&self.bytes, offset) as usize;
        let end = read_index(&self.bytes, offset + IDX) as usize;
        if start > end || end > self.arc_count {
            return Err(INVALID_INDEX);
        }
        Ok((start..end).map(move |index| {
            let id = read_index(&self.bytes, arcs.start + index * IDX);
            let arc = self.arc(id)?;
            if (if forward { arc.from } else { arc.to }) != node {
                return Err(INVALID_INDEX);
            }
            Ok((id, arc))
        }))
    }

    fn point(&self, node: u32) -> [i32; 2] {
        let start = self.points.start + node as usize * 8;
        [
            read_u32(&self.bytes, start) as i32,
            read_u32(&self.bytes, start + 4) as i32,
        ]
    }

    fn shape_count(&self) -> usize {
        self.shapes.len() / 4 - 1
    }

    fn shape_range(&self, index: u32) -> Result<Range<usize>, BackboneError> {
        if index as usize >= self.shape_count() {
            return Err(INVALID_INDEX);
        }
        let slot = self.shapes.start + index as usize * 4;
        let start = read_u32(&self.bytes, slot) as usize;
        let end = read_u32(&self.bytes, slot + 4) as usize;
        if start >= end || end > self.geometry_size {
            return Err(INVALID_INDEX);
        }
        Ok(start..end)
    }
}

pub fn lookup_connector(index: &[u8], id: &str) -> Option<u32> {
    lookup(index, 0..index.len(), id)
}
fn lookup(index: &(impl Packed + ?Sized), slots: Range<usize>, id: &str) -> Option<u32> {
    let key = connector_key(id);
    let mut lo = 0;
    let mut hi = slots.len() / PORT;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let slot = slots.start + mid * PORT;
        let candidate = read_u64(index, slot);
        match candidate.cmp(&key) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return Some(read_index(index, slot + 8)),
        }
    }
    None
}

/// Nodes are listed in CH rank order. Geometry ranges are offsets into the
/// uncompressed stream. Block lengths are compressed file lengths.
pub fn encode_header(
    points: &[[i32; 2]],
    arcs: &[Arc],
    ports: &[(u64, u32)],
    shape_offsets: &[u32],
    blocks: &[u32],
    distance_scale: f32,
    release: &str,
) -> Result<Vec<u8>, BackboneError> {
    if arcs.len() > INDEX_LIMIT
        || points.len() > INDEX_LIMIT
        || shape_offsets.len() > SHAPE_MASK as usize + 1
    {
        return Err(BackboneError("route backbone index exceeds 24 bits"));
    }
    let base_count = arcs
        .iter()
        .take_while(|arc| matches!(arc.detail, ArcDetail::Base { .. }))
        .count();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(MAGIC);
    for value in [
        0,
        points.len(),
        arcs.len(),
        base_count,
        ports.len(),
        shape_offsets.len() - 1,
        blocks.len(),
    ] {
        put_u32(
            &mut bytes,
            value
                .try_into()
                .map_err(|_| BackboneError("route backbone table too large"))?,
        );
    }
    put_u32(&mut bytes, distance_scale.to_bits());
    put_u32(&mut bytes, release.len() as u32);
    for point in points {
        for axis in point {
            put_u32(&mut bytes, *axis as u32);
        }
    }
    for arc in arcs {
        put_index(&mut bytes, arc.from);
        put_index(&mut bytes, arc.to);
        put_u32(&mut bytes, arc.seconds.to_bits());
        match arc.detail {
            ArcDetail::Base { meters, shape } => {
                put_u32(&mut bytes, meters.to_bits());
                put_index(&mut bytes, shape);
            }
            ArcDetail::Shortcut { left, right } => {
                put_index(&mut bytes, left);
                put_index(&mut bytes, right);
            }
        }
    }
    let mut slots = Vec::with_capacity(2);
    for forward in [true, false] {
        let node = |arc: &Arc| {
            if forward {
                arc.from as usize
            } else {
                arc.to as usize
            }
        };
        let mut offsets = vec![0u32; points.len() + 1];
        for arc in arcs {
            offsets[node(arc) + 1] += 1;
        }
        for index in 1..offsets.len() {
            offsets[index] += offsets[index - 1];
        }
        for &offset in &offsets {
            put_index(&mut bytes, offset);
        }
        let mut indices = vec![0u32; arcs.len()];
        for (index, arc) in arcs.iter().enumerate() {
            let position = &mut offsets[node(arc)];
            indices[*position as usize] = index as u32;
            *position += 1;
        }
        slots.push(indices);
    }
    for indices in slots {
        for index in indices {
            put_index(&mut bytes, index);
        }
    }
    for (key, node) in ports {
        bytes.extend_from_slice(&key.to_le_bytes());
        put_index(&mut bytes, *node);
    }
    for &offset in shape_offsets {
        put_u32(&mut bytes, offset);
    }
    let length = bytes.len() + (blocks.len() + 1) * 8 + release.len();
    let length32 =
        u32::try_from(length).map_err(|_| BackboneError("route backbone header too large"))?;
    bytes[8..12].copy_from_slice(&length32.to_le_bytes());
    let mut offset = length as u64;
    bytes.extend_from_slice(&offset.to_le_bytes());
    for &block in blocks {
        offset += u64::from(block);
        bytes.extend_from_slice(&offset.to_le_bytes());
    }
    bytes.extend_from_slice(release.as_bytes());
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use transport_ir::Metric;

    fn fixture() -> Vec<u8> {
        encode_header(
            &[[0, 0]; 3],
            &[
                Arc {
                    from: 1,
                    to: 0,
                    seconds: 1.0,
                    detail: ArcDetail::Base {
                        meters: 1.0,
                        shape: 0,
                    },
                },
                Arc {
                    from: 0,
                    to: 2,
                    seconds: 1.0,
                    detail: ArcDetail::Base {
                        meters: 1.0,
                        shape: 1,
                    },
                },
                Arc {
                    from: 1,
                    to: 2,
                    seconds: 2.0,
                    detail: ArcDetail::Shortcut { left: 0, right: 1 },
                },
            ],
            &[],
            &[0, 2, 4],
            &[8],
            0.0,
            "fixture",
        )
        .unwrap()
    }

    #[test]
    fn opening_checks_block_boundaries_before_search() {
        let mut bytes = fixture();
        let archive = Backbone::open(bytes.clone()).unwrap();
        bytes[archive.blocks.start] ^= 1;
        assert!(matches!(Backbone::open(bytes), Err(BackboneError(_))));
    }

    #[test]
    fn search_rejects_invalid_nodes_arcs_and_adjacency_in_both_header_layouts() {
        let bytes = fixture();
        let archive = Backbone::open(bytes.clone()).unwrap();
        assert!(
            archive
                .search(&[(3, 0.0)], &[(2, 0.0)], Metric::Fastest)
                .is_err()
        );
        for (offset, value) in [
            (archive.arcs.start + 2 * BASE + IDX, 3),
            (archive.out_arcs.start + IDX, 3),
            (archive.outgoing.start + 2 * IDX, 4),
        ] {
            let mut bytes = bytes.clone();
            bytes[offset] = value;
            let mut pages = HeaderPages::default();
            pages.append(&bytes);
            for archive in [
                Backbone::open(bytes).unwrap(),
                Backbone::open_pages(pages).unwrap(),
            ] {
                assert!(archive.validate().is_err());
                assert!(
                    archive
                        .search(&[(1, 0.0)], &[(2, 0.0)], Metric::Fastest)
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn geometry_rejects_invalid_shortcuts_and_shape_ranges() {
        let bytes = fixture();
        let archive = Backbone::open(bytes.clone()).unwrap();
        for offset in [archive.arcs.end - IDX, archive.shapes.start + 4] {
            let mut bytes = bytes.clone();
            bytes[offset] = 0;
            let archive = Backbone::open(bytes).unwrap();
            assert!(archive.validate().is_err());
            let path = archive
                .search(&[(1, 0.0)], &[(2, 0.0)], Metric::Fastest)
                .unwrap()
                .unwrap();
            assert!(matches!(archive.geometry(path), Err(BackboneError(_))));
        }
    }
}
