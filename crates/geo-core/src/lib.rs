//! Bounded, read-only geocoding against an immutable store of compressed blocks.

mod budget;
mod lexicon;
mod manifest;
mod search;

pub use budget::{BlockKind, BlockRef, BlockStore, IoBudget, IoUsage};
pub use lexicon::*;
pub use manifest::{AreaSelection, Manifest, Profile, Section, SectionKind};
pub use search::{
    DOCUMENT_EXPANDED_LIMIT, DOCUMENT_TRANSFER_LIMIT, Directory, Document, DocumentDetails,
    EntitySummary, GeoIndex, Hit, INLINE_DIR_EXPANDED_LIMIT, INLINE_DIR_TRANSFER_LIMIT, INLINE_K,
    IndexRefs, Lexeme, MatchInfo, MatchLevel, MatchRelation, POSTING_EXPANDED_LIMIT, PointSource,
    PostcodeStatus, Posting, PostingBlock, RepresentativeMethod, SEARCH_DIR_EXPANDED_LIMIT,
    SEARCH_DIR_TRANSFER_LIMIT, SHORT_BLOCK_LIMIT, SearchMeta, SearchResult, Summary, TownChunk,
    V3_SEARCH_STAGES, town_prefix_key, town_prefix_keys,
};

use serde::Serialize;
use std::io;

pub const MAX_EXPANDED_BLOCK: usize = 4 * 1024 * 1024;

pub fn encode<T: Serialize>(value: &T) -> io::Result<(Vec<u8>, u32)> {
    let content = serde_json::to_vec(value).map_err(io::Error::other)?;
    encode_bytes(&content)
}

pub fn encode_bytes(content: &[u8]) -> io::Result<(Vec<u8>, u32)> {
    if content.len() > MAX_EXPANDED_BLOCK {
        return Err(io::Error::other("expanded OGX block exceeds 4 MiB"));
    }
    Ok((lz4_flex::block::compress(content), content.len() as u32))
}

fn expand(block: BlockRef, bytes: &[u8]) -> io::Result<Vec<u8>> {
    if bytes.len() != block.compressed as usize || block.expanded as usize > MAX_EXPANDED_BLOCK {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid OGX block size",
        ));
    }
    let raw =
        lz4_flex::block::decompress(bytes, block.expanded as usize).map_err(io::Error::other)?;
    if raw.len() != block.expanded as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "OGX expanded size mismatch",
        ));
    }
    Ok(raw)
}

pub const HEADER_LEN: u64 = 24;
pub const V3_NORMALIZER_VERSION: u32 = 2;
pub const MAX_JS_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Header {
    pub version: u32,
    #[serde(flatten)]
    pub manifest: BlockRef,
}

impl Header {
    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        let bytes = bytes
            .get(..HEADER_LEN as usize)
            .ok_or_else(|| invalid("truncated OGX header"))?;
        let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        if &bytes[..4] != b"OGX\0" || !matches!(version, 2 | 3) {
            return Err(invalid("unsupported OGX header"));
        }
        let header = Self {
            version,
            manifest: BlockRef::from_le_bytes(bytes[8..24].try_into().unwrap()),
        };
        header
            .manifest
            .check_within([HEADER_LEN, u64::MAX], MAX_EXPANDED_BLOCK)?;
        Ok(header)
    }

    pub fn read_manifest<T: serde::de::DeserializeOwned>(
        &self,
        store: &impl BlockStore,
    ) -> io::Result<(T, IoUsage)> {
        let mut budget = IoBudget::new(1, MAX_EXPANDED_BLOCK, MAX_EXPANDED_BLOCK, 1);
        let raw = budget
            .read_bytes(store, self.manifest, BlockKind::Directory, 1)?
            .ok_or_else(|| invalid("OGX manifest exceeds read limit"))?;
        let value: serde_json::Value = serde_json::from_slice(&raw)?;
        if self.version == 3 && value.get("country_filter").is_none() {
            return Err(invalid("OGX v3 manifest lacks country filter metadata"));
        }
        let manifest = serde_json::from_value(value)?;
        Ok((manifest, budget.usage()))
    }

    pub fn validate(
        &self,
        length: u64,
        version: u32,
        normalizer: Option<u32>,
        taxonomy: Option<&str>,
        indices: impl IntoIterator<Item = ([u64; 2], impl std::borrow::Borrow<IndexRefs>)>,
    ) -> io::Result<()> {
        self.manifest
            .check_within([HEADER_LEN, length], MAX_EXPANDED_BLOCK)?;
        if self.version != version
            || !matches!(version, 2 | 3)
            || version == 3
                && (!matches!(normalizer, Some(1 | V3_NORMALIZER_VERSION))
                    || taxonomy.is_none_or(str::is_empty))
        {
            return Err(invalid("unsupported OGX manifest version"));
        }
        let mut previous_end = HEADER_LEN;
        for ([start, end], index) in indices {
            if start < previous_end || end <= start || end > self.manifest.offset {
                return Err(invalid("invalid OGX section range"));
            }
            let index = index.borrow();
            for block in [index.search, index.inline] {
                block.check_within([start, end], MAX_EXPANDED_BLOCK)?;
            }
            match (version, &index.v3) {
                (2, None) => {}
                (3, Some(roots)) => roots.validate([start, end])?,
                _ => return Err(invalid("OGX version and index roots disagree")),
            }
            previous_end = end;
        }
        Ok(())
    }
}

pub(crate) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
