use super::{
    ArcDetail, BLOCK_SIZE, Backbone, BackboneError, BackbonePath, INVALID_INDEX, REVERSED,
    SHAPE_MASK, UNKNOWN, quantize, read_u64, uuid_bytes,
};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet, hash_map::Entry};
use transport_ir::{Coord, Direction, GersInterval};

#[derive(Clone, Copy, Debug, Serialize)]
pub struct BlockRange {
    pub index: usize,
    pub offset: u64,
    pub length: u32,
}

pub struct BackboneRoute {
    pub shape: Vec<Coord>,
    pub intervals: Vec<GersInterval>,
    pub summary_roads: Vec<String>,
    pub distance_m: f64,
    pub duration_s: f64,
    pub access_unknown: bool,
}

struct Shape {
    bytes: Vec<u8>,
}

struct Block {
    range: BlockRange,
    raw_len: usize,
    // Shape index, position in its record, and the portion of this block to copy.
    slices: Vec<(usize, usize, std::ops::Range<usize>)>,
    supplied: bool,
}

pub struct BackboneGeometry {
    shapes: Vec<Shape>,
    blocks: BTreeMap<usize, Block>,
    steps: Vec<(usize, bool)>,
    route: BackboneRoute,
}

impl Backbone {
    pub fn geometry(&self, path: BackbonePath) -> Result<BackboneGeometry, BackboneError> {
        let mut geometry = BackboneGeometry {
            shapes: Vec::new(),
            blocks: BTreeMap::new(),
            steps: Vec::new(),
            route: BackboneRoute {
                shape: Vec::new(),
                intervals: Vec::new(),
                summary_roads: Vec::new(),
                distance_m: 0.0,
                duration_s: 0.0,
                access_unknown: false,
            },
        };
        let mut pending = path.arcs;
        pending.reverse();
        let mut seen = HashMap::new();
        while let Some(id) = pending.pop() {
            let arc = self.arc(id)?;
            match arc.detail {
                ArcDetail::Shortcut { left, right } => {
                    self.validate_shortcut(arc, left, right)?;
                    pending.extend([right, left]);
                }
                ArcDetail::Base { meters, shape } => {
                    if geometry.steps.len() == self.base_count as usize {
                        return Err(INVALID_INDEX);
                    }
                    let key = shape & SHAPE_MASK;
                    let index = match seen.entry(key) {
                        Entry::Occupied(entry) => *entry.get(),
                        Entry::Vacant(entry) => {
                            let index = geometry.shapes.len();
                            let range = self.shape_range(key)?;
                            let mut bytes = Vec::new();
                            bytes.try_reserve_exact(range.len()).map_err(|_| {
                                BackboneError("route geometry record exceeds available memory")
                            })?;
                            bytes.resize(range.len(), 0);
                            geometry.shapes.push(Shape { bytes });
                            for number in range.start / BLOCK_SIZE..=(range.end - 1) / BLOCK_SIZE {
                                let base = number * BLOCK_SIZE;
                                let block = geometry.blocks.entry(number).or_insert_with(|| {
                                    let offset =
                                        read_u64(&self.bytes, self.blocks.start + number * 8);
                                    let next =
                                        read_u64(&self.bytes, self.blocks.start + (number + 1) * 8);
                                    Block {
                                        range: BlockRange {
                                            index: number,
                                            offset,
                                            length: (next - offset) as u32,
                                        },
                                        raw_len: (self.geometry_size - base).min(BLOCK_SIZE),
                                        slices: Vec::new(),
                                        supplied: false,
                                    }
                                });
                                let overlap = range.start.max(base);
                                block.slices.push((
                                    index,
                                    overlap - range.start,
                                    overlap - base..(range.end - base).min(BLOCK_SIZE),
                                ));
                            }
                            entry.insert(index);
                            index
                        }
                    };
                    geometry.steps.push((index, shape & REVERSED != 0));
                    geometry.route.distance_m += f64::from(meters);
                    geometry.route.duration_s += f64::from(arc.seconds);
                    geometry.route.access_unknown |= shape & UNKNOWN != 0;
                }
            }
        }
        Ok(geometry)
    }
}

impl BackboneGeometry {
    pub fn ranges(&self) -> Vec<BlockRange> {
        self.blocks
            .values()
            .filter(|block| !block.supplied)
            .map(|block| block.range)
            .collect()
    }

    pub fn supply(&mut self, index: usize, bytes: &[u8]) -> Result<(), BackboneError> {
        let block = self
            .blocks
            .get_mut(&index)
            .ok_or(BackboneError("unexpected route geometry block"))?;
        if block.range.length as usize != bytes.len() || bytes.len() < 4 {
            return Err(BackboneError("invalid route geometry block length"));
        }
        let raw_len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
        if raw_len != block.raw_len {
            return Err(BackboneError(
                "invalid decompressed route geometry block length",
            ));
        }
        let raw = lz4_flex::decompress_size_prepended(bytes)
            .map_err(|_| BackboneError("invalid compressed route geometry block"))?;
        if raw.len() != raw_len {
            return Err(BackboneError("incomplete route geometry block"));
        }
        for (shape, target, range) in &block.slices {
            let bytes = raw
                .get(range.clone())
                .ok_or(BackboneError("incomplete route geometry block"))?;
            self.shapes[*shape].bytes[*target..*target + bytes.len()].copy_from_slice(bytes);
        }
        block.supplied = true;
        Ok(())
    }

    pub fn finish(mut self) -> Result<BackboneRoute, BackboneError> {
        if self.blocks.values().any(|block| !block.supplied) {
            return Err(BackboneError("route geometry requires more blocks"));
        }
        let mut names = HashSet::new();
        for (index, reverse) in self.steps {
            let mut pieces = decode(&self.shapes[index].bytes)?;
            if reverse {
                pieces.reverse();
                for piece in &mut pieces {
                    piece.points.reverse();
                    piece.interval.direction = match piece.interval.direction {
                        Direction::Forward => Direction::Backward,
                        Direction::Backward => Direction::Forward,
                    };
                }
            }
            for piece in pieces {
                let skip = usize::from(self.route.shape.last() == piece.points.first());
                self.route.shape.extend(piece.points.into_iter().skip(skip));
                self.route.intervals.push(piece.interval);
                if !piece.name.is_empty() && names.insert(piece.name.clone()) {
                    self.route.summary_roads.push(piece.name);
                }
            }
        }
        Ok(self.route)
    }
}

struct Piece {
    interval: GersInterval,
    name: String,
    points: Vec<Coord>,
}

/// Each chain is a stream of original linear references and delta coordinates.
#[derive(Default)]
pub struct GeometryWriter {
    bytes: Vec<u8>,
    previous: [i32; 2],
}

impl GeometryWriter {
    fn varint(&mut self, mut value: u32) {
        while value >= 128 {
            self.bytes.push((value as u8) | 128);
            value >>= 7;
        }
        self.bytes.push(value as u8);
    }

    fn string(&mut self, text: &str) {
        self.varint(text.len() as u32);
        self.bytes.extend_from_slice(text.as_bytes());
    }

    pub fn push(&mut self, interval: &GersInterval, name: &str, points: &[Coord]) {
        let uuid = uuid_bytes(&interval.gers_id);
        let partial = interval.between_start != 0.0 || interval.between_end != 1.0;
        self.bytes.push(
            u8::from(uuid.is_some())
                | u8::from(partial) << 1
                | u8::from(interval.direction == Direction::Backward) << 2,
        );
        if let Some(uuid) = uuid {
            self.bytes.extend_from_slice(&uuid);
        } else {
            self.string(&interval.gers_id);
        }
        if partial {
            for fraction in [interval.between_start, interval.between_end] {
                self.bytes.extend_from_slice(&fraction.to_le_bytes());
            }
        }
        self.string(name);
        self.varint(points.len() as u32);
        for &point in points {
            for (axis, coordinate) in quantize(point).into_iter().enumerate() {
                let delta = coordinate - self.previous[axis];
                self.varint(((delta << 1) ^ (delta >> 31)) as u32);
                self.previous[axis] = coordinate;
            }
        }
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (value, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(value)
    }

    fn varint(&mut self) -> Option<u32> {
        let mut value = 0;
        for shift in (0..=28).step_by(7) {
            let byte = u32::from(self.take(1)?[0]);
            if shift == 28 && byte > 15 {
                return None;
            }
            value |= (byte & 127) << shift;
            if byte < 128 {
                return Some(value);
            }
        }
        None
    }

    fn string(&mut self) -> Option<String> {
        let len = self.varint()? as usize;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    fn piece(&mut self, previous: &mut [i32; 2]) -> Option<Piece> {
        let flags = self.take(1)?[0];
        if flags > 7 {
            return None;
        }
        let gers_id = if flags & 1 == 0 {
            self.string()?
        } else {
            let bytes = self.take(16)?;
            let mut id = String::with_capacity(36);
            use std::fmt::Write;
            for (index, byte) in bytes.iter().enumerate() {
                if matches!(index, 4 | 6 | 8 | 10) {
                    id.push('-');
                }
                write!(id, "{byte:02x}").ok()?;
            }
            id
        };
        let (between_start, between_end) = if flags & 2 == 0 {
            (0.0, 1.0)
        } else {
            let start = f64::from_le_bytes(self.take(8)?.try_into().ok()?);
            let end = f64::from_le_bytes(self.take(8)?.try_into().ok()?);
            if !(0.0..=1.0).contains(&start) || !(start..=1.0).contains(&end) {
                return None;
            }
            (start, end)
        };
        let direction = if flags & 4 == 0 {
            Direction::Forward
        } else {
            Direction::Backward
        };
        let name = self.string()?;
        let count = self.varint()? as usize;
        if !(2..=self.0.len() / 2).contains(&count) {
            return None;
        }
        let mut points = Vec::with_capacity(count);
        for _ in 0..count {
            for coordinate in previous.iter_mut() {
                let value = self.varint()?;
                let delta = (value >> 1) as i32 ^ -((value & 1) as i32);
                *coordinate = coordinate.checked_add(delta)?;
            }
            points.push(previous.map(|axis| f64::from(axis) / 1_000_000.0));
        }
        Some(Piece {
            interval: GersInterval {
                gers_id,
                between_start,
                between_end,
                direction,
            },
            name,
            points,
        })
    }
}

fn decode(bytes: &[u8]) -> Result<Vec<Piece>, BackboneError> {
    let mut cursor = Cursor(bytes);
    let mut pieces = Vec::new();
    let mut previous = [0; 2];
    while !cursor.0.is_empty() {
        pieces.push(
            cursor
                .piece(&mut previous)
                .ok_or(BackboneError("invalid route geometry record"))?,
        );
    }
    Ok(pieces)
}
