use crate::{BlockRef, Lexeme};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ChunkDirectory(pub Vec<(String, BlockRef)>);

impl ChunkDirectory {
    pub(crate) fn validate(&self) -> io::Result<()> {
        validate_keys(&self.0)
    }

    pub(crate) fn block_for(&self, key: &str) -> Option<BlockRef> {
        let end = self.0.partition_point(|(min, _)| min.as_str() <= key);
        end.checked_sub(1).map(|index| self.0[index].1)
    }

    pub(crate) fn blocks_for_prefix(&self, prefix: &str) -> impl Iterator<Item = BlockRef> + '_ {
        let start = self
            .0
            .partition_point(|(min, _)| min.as_str() <= prefix)
            .saturating_sub(1);
        let end = self
            .0
            .partition_point(|(min, _)| min.as_str() < prefix || min.starts_with(prefix));
        self.0[start..end].iter().map(|(_, block)| *block)
    }
}

pub type LexicalChunk = Vec<(String, Lexeme)>;

pub(crate) fn validate_keys<T>(rows: &[(String, T)]) -> io::Result<()> {
    if rows.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "OGX keys are not strictly sorted",
        ));
    }
    Ok(())
}

pub(crate) fn exact<'a, T>(rows: &'a [(String, T)], key: &str) -> Option<&'a T> {
    let index = rows
        .binary_search_by(|(term, _)| term.as_str().cmp(key))
        .ok()?;
    Some(&rows[index].1)
}

pub(crate) fn prefixed_rows<'a, T>(
    rows: &'a [(String, T)],
    prefix: &'a str,
) -> impl Iterator<Item = &'a (String, T)> {
    let start = rows.partition_point(|(term, _)| term.as_str() < prefix);
    rows[start..]
        .iter()
        .take_while(move |(term, _)| term.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_exact_floor_and_all_chunks_overlapping_a_prefix() {
        let blocks: Vec<_> = ["abc", "渋谷駅前", "渋谷駅前店", "渋谷駅西口", "青山"]
            .into_iter()
            .enumerate()
            .map(|(offset, key)| {
                (
                    key.into(),
                    BlockRef {
                        offset: offset as u64,
                        compressed: 1,
                        expanded: 1,
                    },
                )
            })
            .collect();
        let ends = ChunkDirectory(blocks);
        assert_eq!(ends.block_for("aaa"), None);
        assert_eq!(ends.block_for("abc").unwrap().offset, 0);
        assert_eq!(ends.block_for("渋谷駅前店").unwrap().offset, 2);
        assert_eq!(ends.block_for("渋谷駅前支店").unwrap().offset, 2);
        assert_eq!(ends.block_for("青山通り").unwrap().offset, 4);
        let chunks = |prefix| {
            ends.blocks_for_prefix(prefix)
                .map(|block| block.offset)
                .collect::<Vec<_>>()
        };
        assert_eq!(chunks("渋谷駅前"), [1, 2]);
        assert_eq!(chunks("渋谷駅"), [0, 1, 2, 3]);
        assert!(chunks("aaa").is_empty());
        assert_eq!(chunks("青山通り"), [4]);
    }
}

pub const PAGE_LIMIT: usize = 64 * 1024;
pub const SPATIAL_ROWS: usize = 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct TreeRoot {
    pub root: BlockRef,
    pub height: u8,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct V3Roots {
    pub admin: TreeRoot,
    pub address: TreeRoot,
    pub names: TreeRoot,
    pub grams: TreeRoot,
    pub categories: TreeRoot,
    pub label_slugs: std::collections::BTreeMap<String, Vec<String>>,
    pub spatial_roots: std::collections::BTreeMap<String, BlockRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address_directory: Option<ChunkDirectory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grams_directory: Option<ChunkDirectory>,
}

impl V3Roots {
    pub(crate) fn validate(&self, section: [u64; 2]) -> io::Result<()> {
        for tree in [
            self.admin,
            self.address,
            self.names,
            self.grams,
            self.categories,
        ] {
            if tree.height > 32 {
                return Err(crate::invalid("invalid OGX tree height"));
            }
            tree.root.check_within(section, PAGE_LIMIT)?;
        }
        for (tree, directory) in [
            (self.address, self.address_directory.as_ref()),
            (self.grams, self.grams_directory.as_ref()),
        ] {
            if let Some(directory) = directory {
                directory.validate()?;
                if tree.height == 0 || directory.0.is_empty() {
                    return Err(crate::invalid("invalid OGX root directory hint"));
                }
                for (key, child) in &directory.0 {
                    child.check_within([section[0], tree.root.offset], PAGE_LIMIT)?;
                    if !valid_key(key) {
                        return Err(crate::invalid("invalid OGX tree key encoding"));
                    }
                }
            }
        }
        for block in self.spatial_roots.values() {
            block.check_within(section, PAGE_LIMIT)?;
        }
        for slugs in self.label_slugs.values() {
            if slugs.is_empty()
                || slugs.windows(2).any(|pair| pair[0] >= pair[1])
                || slugs
                    .iter()
                    .any(|slug| !self.spatial_roots.contains_key(slug))
            {
                return Err(crate::invalid("invalid OGX category label mapping"));
            }
        }
        Ok(())
    }
}

pub fn key<'a>(segments: impl IntoIterator<Item = &'a str>) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut result = String::new();
    for (index, segment) in segments.into_iter().enumerate() {
        if index != 0 {
            result.push('/');
        }
        for byte in segment.bytes() {
            result.push(HEX[(byte >> 4) as usize] as char);
            result.push(HEX[(byte & 15) as usize] as char);
        }
    }
    result
}

pub(crate) fn valid_key(key: &str) -> bool {
    let Some((namespace, segments)) = key.split_once('/') else {
        return false;
    };
    matches!(namespace, "0" | "1")
        && segments.split('/').all(|part| {
            part.len().is_multiple_of(2)
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

pub(crate) fn decode_key_segment(segment: &str) -> io::Result<String> {
    let bytes = (0..segment.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&segment[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    String::from_utf8(bytes).map_err(io::Error::other)
}

pub fn reading_key(text: &str) -> String {
    reading_key_with_notation(text, geo_text_norm::PlaceNotation::FoldKe)
}

pub(crate) fn reading_key_with_notation(
    text: &str,
    notation: geo_text_norm::PlaceNotation,
) -> String {
    let normalized = geo_text_norm::normalize(text);
    let mut result = String::with_capacity(normalized.len());
    for ch in normalized.chars().map(|ch| notation.fold(ch)) {
        match ch {
            '\u{30a1}'..='\u{30f6}' | '\u{30fd}'..='\u{30fe}' => {
                result.push(char::from_u32(ch as u32 - 0x60).unwrap())
            }
            'ヷ' | 'ヸ' | 'ヹ' | 'ヺ' => {
                result.push(match ch {
                    'ヷ' => 'わ',
                    'ヸ' => 'ゐ',
                    'ヹ' => 'ゑ',
                    _ => 'を',
                });
                result.push('\u{3099}');
            }
            _ => result.push(ch),
        }
    }
    result
}

pub fn bigrams(text: &str) -> Vec<String> {
    let mut grams = std::collections::BTreeSet::new();
    let mut chars = text.chars();
    if let Some(mut left) = chars.next() {
        for right in chars {
            if !left.is_whitespace() && !right.is_whitespace() {
                grams.insert(String::from_iter([left, right]));
            }
            left = right;
        }
    }
    grams.into_iter().collect()
}

pub fn valid_point([lon, lat]: [f64; 2]) -> bool {
    (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat)
}

pub fn name_rank(exact: bool, kind: &str, support: u32, priority: i32) -> i32 {
    let variant = kind.split_once('@').map_or(kind, |(variant, _)| variant);
    let authority = match variant {
        "primary" | "qualified" | "official" => 300,
        "admin_short" | "reading_short" => 310,
        "common" => 290,
        "station" => 298,
        "category" => 200,
        "boundary" => 160,
        _ => 270,
    };
    let cluster = if support > 0 {
        4_000 + 40 * support.min(99) as i32
    } else {
        0
    };
    12_000 * i32::from(exact) + 10 * authority + priority.clamp(-500, 500) * 10 + cluster
}

#[derive(Debug, Deserialize, Serialize)]
pub struct NamePosting(
    pub BlockRef,
    pub String,
    pub Option<String>,
    pub String,
    pub Option<String>,
    pub u32,
    pub i32,
);

#[derive(Debug, Deserialize, Serialize)]
pub struct GramPosting(pub String, pub BlockRef, pub String, pub u32, pub i32);

#[derive(Debug, Deserialize, Serialize)]
pub struct AdminPosting(pub String, pub String, pub Vec<String>, pub BlockRef);

#[derive(Debug, Deserialize, Serialize)]
pub struct StreetPosting(pub String, pub String, pub BlockRef);

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct SpatialPoint {
    pub cell: u32,
    pub point: [f64; 2],
    pub document: BlockRef,
    pub evidence: u8,
    pub status: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct SpatialChild {
    pub bounds: [i32; 4],
    pub block: BlockRef,
}

pub enum SpatialPage {
    Branch(Vec<SpatialChild>),
    Leaf(Vec<SpatialPoint>),
}

impl SpatialPage {
    pub fn encode(&self) -> Vec<u8> {
        let (kind, count) = match self {
            Self::Branch(nodes) => (1, nodes.len()),
            Self::Leaf(points) => (2, points.len()),
        };
        let mut bytes = vec![kind, 1, 0, 0];
        bytes.extend((count as u32).to_le_bytes());
        match self {
            Self::Branch(nodes) => {
                for node in nodes {
                    for bound in node.bounds {
                        bytes.extend(bound.to_le_bytes());
                    }
                    bytes.extend(node.block.to_le_bytes());
                }
            }
            Self::Leaf(points) => {
                for point in points {
                    bytes.extend(point.cell.to_le_bytes());
                    for coord in point.point {
                        bytes.extend(coord.to_le_bytes());
                    }
                    bytes.extend(point.document.to_le_bytes());
                    bytes.extend([point.evidence, point.status, 0, 0]);
                }
            }
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let header = bytes
            .get(..8)
            .ok_or_else(|| crate::invalid("truncated OGX spatial page"))?;
        let width = match header[..4] {
            [1, 1, 0, 0] => 32,
            [2, 1, 0, 0] => 40,
            _ => return Err(crate::invalid("invalid OGX spatial page header")),
        };
        let count = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        if count == 0 || count > SPATIAL_ROWS || bytes.len() != 8 + width * count {
            return Err(crate::invalid("invalid OGX spatial page length"));
        }
        let rows = bytes[8..].chunks_exact(width);
        if width == 32 {
            return rows
                .map(|row| {
                    let bounds = std::array::from_fn(|i| {
                        i32::from_le_bytes(row[i * 4..i * 4 + 4].try_into().unwrap())
                    });
                    let [w, s, e, n] = bounds;
                    if w > e
                        || s > n
                        || !valid_point([f64::from(w) / 1e7, f64::from(s) / 1e7])
                        || !valid_point([f64::from(e) / 1e7, f64::from(n) / 1e7])
                    {
                        return Err(crate::invalid("invalid OGX spatial bounds"));
                    }
                    Ok(SpatialChild {
                        bounds,
                        block: BlockRef::from_le_bytes(row[16..32].try_into().unwrap()),
                    })
                })
                .collect::<io::Result<_>>()
                .map(Self::Branch);
        }
        let mut previous = None;
        rows.map(|row| {
            let cell = u32::from_le_bytes(row[..4].try_into().unwrap());
            let point = [
                f64::from_le_bytes(row[4..12].try_into().unwrap()),
                f64::from_le_bytes(row[12..20].try_into().unwrap()),
            ];
            let evidence = row[36];
            let status = row[37];
            let document = BlockRef::from_le_bytes(row[20..36].try_into().unwrap());
            let order = (morton_order(point), document);
            if !valid_point(point)
                || cell != order.0.0
                || evidence == 0
                || evidence > 15
                || status > 2
                || row[38..] != [0, 0]
                || previous.is_some_and(|last| last >= order)
            {
                return Err(crate::invalid("invalid OGX spatial row"));
            }
            previous = Some(order);
            Ok(SpatialPoint {
                cell,
                point,
                document,
                evidence,
                status,
            })
        })
        .collect::<io::Result<_>>()
        .map(Self::Leaf)
    }
}

pub fn morton_order([lon, lat]: [f64; 2]) -> (u32, u32) {
    fn spread(mut bits: u32) -> u32 {
        bits = (bits | (bits << 8)) & 0x00ff_00ff;
        bits = (bits | (bits << 4)) & 0x0f0f_0f0f;
        bits = (bits | (bits << 2)) & 0x3333_3333;
        (bits | (bits << 1)) & 0x5555_5555
    }
    let x = ((lon + 180.0) * 100.0).clamp(0.0, 36_000.0 - 1e-9);
    let y = ((lat + 90.0) * 100.0).clamp(0.0, 18_000.0 - 1e-9);
    let morton = |x, y| spread(x) | (spread(y) << 1);
    (
        morton(x as u32, y as u32),
        morton((x.fract() * 65_536.0) as u32, (y.fract() * 65_536.0) as u32),
    )
}

pub fn compact_address_key(text: &str) -> String {
    geo_text_norm::PlaceNotation::FoldKe.compact(text)
}

#[cfg(test)]
mod physical_v3_tests {
    use super::*;

    #[test]
    fn folds_katakana_and_preserves_voicing_small_kana_and_chouon() {
        assert_eq!(reading_key("ｻｯﾎﾟﾛ"), "さっぽろ");
        assert_eq!(reading_key("ガッコー ヴ"), "がっこー ゔ");
        assert_eq!(reading_key("かなカナ"), "かなかな");
        assert_eq!(reading_key("東京都庁"), "東京都庁");
        assert_eq!(reading_key("ヷ"), "わ\u{3099}");
        assert_eq!(reading_key("鎌ヶ谷"), reading_key("鎌ケ谷"));
        assert_eq!(reading_key("鎌ｹ谷"), reading_key("鎌ケ谷"));
    }

    #[test]
    fn spatial_codec_rejects_truncation_invalid_coordinates_and_bad_rows() {
        let point = [139.71, 35.66];
        let row = SpatialPoint {
            cell: morton_order(point).0,
            point,
            document: BlockRef {
                offset: (1 << 32) + 32,
                compressed: 40,
                expanded: 60,
            },
            evidence: 1,
            status: 0,
        };
        let page = SpatialPage::Leaf(vec![row]).encode();
        let SpatialPage::Leaf(rows) = SpatialPage::decode(&page).unwrap() else {
            panic!("expected a leaf");
        };
        assert_eq!(rows[0].document, row.document);
        assert_eq!(rows[0].point, point);
        assert!(SpatialPage::decode(&page[..47]).is_err());
        let mut broken = page.clone();
        broken[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(SpatialPage::decode(&broken).is_err());
        let mut broken = page.clone();
        broken[12..20].copy_from_slice(&f64::NAN.to_le_bytes());
        assert!(SpatialPage::decode(&broken).is_err());
        let mut broken = page;
        broken[47] = 1;
        assert!(SpatialPage::decode(&broken).is_err());
        let duplicate = SpatialPage::Leaf(vec![row, row]).encode();
        assert!(SpatialPage::decode(&duplicate).is_err());
        assert!(
            row.document
                .check_within([24, 1 << 32], PAGE_LIMIT)
                .is_err()
        );
    }
}

pub fn chome_stem(street: &str) -> Option<&str> {
    let stem = street.strip_suffix("丁目")?;
    let base = stem.trim_end_matches(|ch: char| {
        ch.is_ascii_digit() || "〇零一二三四五六七八九十百".contains(ch)
    });
    (!base.is_empty() && base != stem).then_some(base)
}
