//! Pure-Rust WebAssembly bindings for `geo-core` (OGX v2/v3) and `match-core` (OMG v1/v2).

mod route;
use geo_core::{
    BlockRef, BlockStore, GeoIndex, HEADER_LEN as OGX_HEADER_LEN, Header, IndexRefs,
    MAX_EXPANDED_BLOCK, MAX_JS_INTEGER, SearchResult, V3_SEARCH_STAGES,
};
use match_core::{
    MatchGraph, MatchOptions, MatchResult, ObservationSeq, Preset, match_observations,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, VecDeque},
    io,
    rc::Rc,
};
use wasm_bindgen::prelude::*;

pub use geo_core::{AreaSelection, Manifest, Profile, Section, SectionKind};

/// In-memory `BlockStore` backed by an owned byte slice of an OGX v2/v3 archive.
pub struct SliceStore {
    bytes: Vec<u8>,
}

impl SliceStore {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    fn range(&self, block: BlockRef) -> io::Result<(usize, usize)> {
        let len = self.bytes.len() as u64;
        if block.offset < OGX_HEADER_LEN
            || block.compressed == 0
            || block
                .offset
                .checked_add(u64::from(block.compressed))
                .is_none_or(|end| end > len)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "OGX block lies outside archive",
            ));
        }
        let start = usize::try_from(block.offset).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "OGX block offset exceeds platform address space",
            )
        })?;
        let end = start
            .checked_add(block.compressed as usize)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "OGX block range overflow")
            })?;
        Ok((start, end))
    }
}

impl BlockStore for SliceStore {
    fn fetch(&self, block: BlockRef) -> io::Result<Vec<u8>> {
        let (start, end) = self.range(block)?;
        Ok(self.bytes[start..end].to_vec())
    }
}

/// Pure-Rust in-memory OGX v2/v3 geocoder archive.
pub struct GeoArchive {
    manifest: Manifest,
    index: GeoIndex<SliceStore>,
}

impl GeoArchive {
    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        let header = Header::parse(&bytes)?;
        let manifest_block = header.manifest;
        let length = bytes.len() as u64;
        let store = SliceStore::new(bytes);
        store.range(manifest_block)?;
        let (manifest, _): (Manifest, _) = header.read_manifest(&store)?;
        manifest.validate(header, length)?;
        let sections = manifest.sections.iter().map(|s| s.index.clone()).collect();
        let index = GeoIndex::new(store, sections)
            .with_normalizer_version(manifest.normalizer_version)
            .with_ranges(manifest.ranges());
        Ok(Self { manifest, index })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn manifest_json(&self) -> Result<String, String> {
        serde_json::to_string(&self.manifest).map_err(|err| err.to_string())
    }

    pub fn autocomplete(&self, query: &str) -> io::Result<SearchResult> {
        self.index.autocomplete(query)
    }

    pub fn search(
        &self,
        query: &str,
        focus_lon: Option<f64>,
        focus_lat: Option<f64>,
    ) -> io::Result<SearchResult> {
        let focus = match (focus_lon, focus_lat) {
            (Some(lon), Some(lat)) => Some([lon, lat]),
            (None, None) => None,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "both focus_lon and focus_lat must be provided together",
                ));
            }
        };
        self.index.search(query, focus)
    }
}

/// Parse a bare or Feature-wrapped GeoJSON LineString into observations.
pub fn parse_observations(input: &str, preset: &Preset) -> Result<ObservationSeq, String> {
    ObservationSeq::from_geojson(input, preset)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MatchGraphSummary {
    pub release_id: String,
    pub node_count: usize,
    pub original_count: usize,
    pub edge_count: usize,
    pub restriction_count: usize,
}

/// Pure-Rust in-memory OMG v1/v2 map-matching engine.
pub struct MatchEngine {
    graph: MatchGraph,
}

impl MatchEngine {
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let graph = MatchGraph::decode(bytes)?;
        Ok(Self { graph })
    }

    pub fn summary(&self) -> MatchGraphSummary {
        let transport = self.graph.transport();
        MatchGraphSummary {
            release_id: self.graph.release_id().to_owned(),
            node_count: transport.nodes.len(),
            original_count: transport.originals.len(),
            edge_count: transport.edges.len(),
            restriction_count: transport.restrictions.len(),
        }
    }

    pub fn summary_json(&self) -> Result<String, String> {
        serde_json::to_string(&self.summary()).map_err(|err| err.to_string())
    }

    pub fn match_geojson(
        &self,
        geojson: &str,
        preset_toml: Option<&str>,
        diagnostic_allow_violations: bool,
        trace: bool,
        timezone: Option<String>,
    ) -> Result<MatchResult, String> {
        let preset = match preset_toml {
            Some(text) => Preset::from_toml(text)?,
            None => Preset::default(),
        };
        let observations = parse_observations(geojson, &preset)?;
        let options = MatchOptions {
            diagnostic_allow_violations,
            trace,
            timezone,
        };
        match_observations(&self.graph, &observations, &preset, &options)
    }
}

/// WebAssembly wrapper around `GeoArchive`.
#[wasm_bindgen]
pub struct WasmGeoArchive {
    inner: GeoArchive,
}

#[wasm_bindgen]
impl WasmGeoArchive {
    #[wasm_bindgen(constructor)]
    pub fn new(bytes: Vec<u8>) -> Result<WasmGeoArchive, JsValue> {
        GeoArchive::from_bytes(bytes)
            .map(|inner| Self { inner })
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn manifest_json(&self) -> Result<String, JsValue> {
        self.inner
            .manifest_json()
            .map_err(|err| JsValue::from_str(&err))
    }

    pub fn autocomplete(&self, query: &str) -> Result<String, JsValue> {
        let result = self
            .inner
            .autocomplete(query)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        serde_json::to_string(&result).map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn search(
        &self,
        query: &str,
        focus_lon: Option<f64>,
        focus_lat: Option<f64>,
    ) -> Result<String, JsValue> {
        let result = self
            .inner
            .search(query, focus_lon, focus_lat)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        serde_json::to_string(&result).map_err(|err| JsValue::from_str(&err.to_string()))
    }
}

const RANGE_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

struct RangeCacheStore<'a> {
    warm: &'a HashMap<BlockRef, Vec<u8>>,
    fresh: &'a HashMap<BlockRef, Vec<u8>>,
    decoded: &'a RefCell<HashMap<BlockRef, Rc<[u8]>>>,
    is_remote: bool,
    allow_fetch: bool,
    missing: &'a RefCell<BTreeSet<BlockRef>>,
}

impl BlockStore for RangeCacheStore<'_> {
    fn cached(&self, block: BlockRef) -> Option<Vec<u8>> {
        self.warm.get(&block).cloned()
    }

    fn is_cached(&self, block: BlockRef) -> bool {
        self.warm.contains_key(&block)
    }

    fn expanded(&self, block: BlockRef) -> Option<Rc<[u8]>> {
        self.decoded.borrow().get(&block).cloned()
    }

    fn remember_expanded(&self, block: BlockRef, bytes: Rc<[u8]>) {
        self.decoded.borrow_mut().insert(block, bytes);
    }

    fn prefetch(&self, blocks: &[BlockRef]) {
        let mut missing = self.missing.borrow_mut();
        for &b in blocks {
            if !self.warm.contains_key(&b) && !self.fresh.contains_key(&b) {
                missing.insert(b);
            }
        }
    }

    fn fetch(&self, block: BlockRef) -> io::Result<Vec<u8>> {
        if let Some(bytes) = self.fresh.get(&block) {
            return Ok(bytes.clone());
        }
        if let Some(bytes) = self.warm.get(&block) {
            return Ok(bytes.clone());
        }
        self.missing.borrow_mut().insert(block);
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "OGX block not yet fetched",
        ))
    }

    fn readable(&self, block: BlockRef) -> bool {
        self.allow_fetch || self.warm.contains_key(&block) || self.fresh.contains_key(&block)
    }

    fn is_remote(&self) -> bool {
        self.is_remote
    }
}

#[derive(Serialize)]
#[serde(untagged)]
enum RangeStepOutput {
    Need { done: bool, need: Vec<BlockRef> },
    Done { done: bool, result: SearchResult },
}

#[derive(PartialEq)]
enum RangeQuery {
    Autocomplete {
        text: String,
        remote: bool,
    },
    Search {
        text: String,
        focus: Option<[f64; 2]>,
        remote: bool,
    },
}

/// Step-based Range-Read OGX v2/v3 archive for multi-GB nationwide indexes without loading the whole file into RAM.
#[wasm_bindgen]
pub struct WasmRangeGeoArchive {
    manifest: Manifest,
    sections: Vec<IndexRefs>,
    warm: HashMap<BlockRef, Vec<u8>>,
    warm_order: VecDeque<BlockRef>,
    warm_bytes: usize,
    fresh: HashMap<BlockRef, Vec<u8>>,
    decoded: RefCell<HashMap<BlockRef, Rc<[u8]>>>,
    pending: BTreeSet<BlockRef>,
    query: Option<RangeQuery>,
    rounds: usize,
}

#[wasm_bindgen]
impl WasmRangeGeoArchive {
    /// Parse the 24-byte OGX header and return its version and manifest range as JSON.
    pub fn parse_header(header_bytes: &[u8]) -> Result<String, JsValue> {
        let header =
            Header::parse(header_bytes).map_err(|err| JsValue::from_str(&err.to_string()))?;
        header
            .manifest
            .check_within([OGX_HEADER_LEN, MAX_JS_INTEGER], MAX_EXPANDED_BLOCK)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        serde_json::to_string(&header).map_err(|err| JsValue::from_str(&err.to_string()))
    }

    /// Initialize from the manifest BlockRef JSON and the fetched compressed manifest bytes.
    #[wasm_bindgen(constructor)]
    pub fn new(
        file_len: f64,
        manifest_ref_json: &str,
        manifest_bytes: Vec<u8>,
    ) -> Result<WasmRangeGeoArchive, JsValue> {
        if file_len.fract() != 0.0
            || !(OGX_HEADER_LEN as f64..=MAX_JS_INTEGER as f64).contains(&file_len)
        {
            return Err(JsValue::from_str("invalid OGX file length"));
        }
        let len = file_len as u64;
        let header: Header = serde_json::from_str(manifest_ref_json)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        let manifest_block = header.manifest;
        manifest_block
            .check_within([OGX_HEADER_LEN, len], MAX_EXPANDED_BLOCK)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        let mut fresh = HashMap::new();
        fresh.insert(manifest_block, manifest_bytes);
        let warm = HashMap::new();
        let missing = RefCell::new(BTreeSet::new());
        let decoded = RefCell::new(HashMap::new());
        let store = RangeCacheStore {
            warm: &warm,
            fresh: &fresh,
            decoded: &decoded,
            is_remote: false,
            allow_fetch: true,
            missing: &missing,
        };
        let (manifest, _): (Manifest, _) = header
            .read_manifest(&store)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        manifest
            .validate(header, len)
            .map_err(|err| JsValue::from_str(&err.to_string()))?;
        let sections = manifest.sections.iter().map(|s| s.index.clone()).collect();
        Ok(Self {
            manifest,
            sections,
            warm: HashMap::new(),
            warm_order: VecDeque::new(),
            warm_bytes: 0,
            fresh: HashMap::new(),
            decoded: RefCell::new(HashMap::new()),
            pending: BTreeSet::new(),
            query: None,
            rounds: 0,
        })
    }

    pub fn manifest_json(&self) -> Result<String, JsValue> {
        serde_json::to_string(&self.manifest).map_err(|err| JsValue::from_str(&err.to_string()))
    }

    /// Supply a freshly fetched compressed block for the current in-flight query.
    pub fn put_block(
        &mut self,
        offset: f64,
        compressed: u32,
        expanded: u32,
        bytes: Vec<u8>,
    ) -> Result<(), JsValue> {
        self.supply_block(offset, compressed, expanded, bytes)
            .map_err(JsValue::from_str)
    }

    fn supply_block(
        &mut self,
        offset: f64,
        compressed: u32,
        expanded: u32,
        bytes: Vec<u8>,
    ) -> Result<(), &'static str> {
        if offset.fract() != 0.0
            || !(OGX_HEADER_LEN as f64..=MAX_JS_INTEGER as f64).contains(&offset)
            || compressed == 0
            || expanded == 0
            || bytes.len() != compressed as usize
        {
            self.clear_fresh();
            return Err("invalid OGX block range or size");
        }
        let block = BlockRef {
            offset: offset as u64,
            compressed,
            expanded,
        };
        if !self.pending.remove(&block) {
            self.clear_fresh();
            return Err("unrequested OGX block");
        }
        self.fresh.insert(block, bytes);
        Ok(())
    }

    /// Release idle geocoding blocks before a two-tile or national road search.
    pub fn clear_warm(&mut self) {
        self.warm.clear();
        self.warm_order.clear();
        self.warm_bytes = 0;
    }

    /// Promote freshly fetched blocks into the bounded warm FIFO cache after a query completes.
    fn promote_fresh(&mut self) {
        let drained: Vec<_> = self.fresh.drain().collect();
        for (block, bytes) in drained {
            if self.warm.contains_key(&block) {
                continue;
            }
            let size = bytes.len();
            if size > RANGE_CACHE_MAX_BYTES / 2 {
                continue;
            }
            while self.warm_bytes + size > RANGE_CACHE_MAX_BYTES {
                if let Some(old) = self.warm_order.pop_front() {
                    if let Some(removed) = self.warm.remove(&old) {
                        self.warm_bytes = self.warm_bytes.saturating_sub(removed.len());
                    }
                } else {
                    break;
                }
            }
            self.warm_bytes += size;
            self.warm.insert(block, bytes);
            self.warm_order.push_back(block);
        }
    }

    /// Clear any unpromoted fresh blocks (e.g. if a caller aborts a query).
    pub fn clear_fresh(&mut self) {
        self.query = None;
        self.rounds = 0;
        self.pending.clear();
        self.decoded.get_mut().clear();
        self.fresh.clear();
    }

    pub fn step_autocomplete(&mut self, query: &str, is_remote: bool) -> Result<String, JsValue> {
        self.start_request(RangeQuery::Autocomplete {
            text: query.to_owned(),
            remote: is_remote,
        });
        if !self.pending.is_empty() {
            return self.requested_blocks();
        }
        let missing = RefCell::new(BTreeSet::new());
        let outcome = {
            let store = RangeCacheStore {
                warm: &self.warm,
                fresh: &self.fresh,
                decoded: &self.decoded,
                is_remote,
                allow_fetch: self.rounds < self.fetch_round_limit(),
                missing: &missing,
            };
            let index = GeoIndex::new(store, self.sections.clone())
                .with_normalizer_version(self.manifest.normalizer_version)
                .with_ranges(self.manifest.ranges());
            index.autocomplete(query)
        };
        self.finish_step(outcome, missing)
    }

    pub fn step_search(
        &mut self,
        query: &str,
        focus_lon: Option<f64>,
        focus_lat: Option<f64>,
        is_remote: bool,
    ) -> Result<String, JsValue> {
        let focus = match (focus_lon, focus_lat) {
            (Some(lon), Some(lat)) => Some([lon, lat]),
            (None, None) => None,
            _ => {
                return Err(JsValue::from_str(
                    "both focus_lon and focus_lat must be provided together",
                ));
            }
        };
        self.start_request(RangeQuery::Search {
            text: query.to_owned(),
            focus,
            remote: is_remote,
        });
        if !self.pending.is_empty() {
            return self.requested_blocks();
        }
        let missing = RefCell::new(BTreeSet::new());
        let outcome = {
            let store = RangeCacheStore {
                warm: &self.warm,
                fresh: &self.fresh,
                decoded: &self.decoded,
                is_remote,
                allow_fetch: self.rounds < self.fetch_round_limit(),
                missing: &missing,
            };
            let index = GeoIndex::new(store, self.sections.clone())
                .with_normalizer_version(self.manifest.normalizer_version)
                .with_ranges(self.manifest.ranges());
            index.search(query, focus)
        };
        self.finish_step(outcome, missing)
    }

    fn start_request(&mut self, query: RangeQuery) {
        if self.query.as_ref() != Some(&query) {
            self.clear_fresh();
            self.query = Some(query);
        }
    }

    fn fetch_round_limit(&self) -> usize {
        if self.manifest.format_version == 3 {
            V3_SEARCH_STAGES
        } else {
            5
        }
    }

    fn requested_blocks(&self) -> Result<String, JsValue> {
        let need = self.pending.iter().copied().collect();
        serde_json::to_string(&RangeStepOutput::Need { done: false, need })
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    fn finish_step(
        &mut self,
        outcome: io::Result<SearchResult>,
        missing: RefCell<BTreeSet<BlockRef>>,
    ) -> Result<String, JsValue> {
        match outcome {
            Ok(mut result) => {
                result.meta.io.stages = result.meta.io.stages.max(self.rounds);
                self.promote_fresh();
                self.clear_fresh();
                serde_json::to_string(&RangeStepOutput::Done { done: true, result })
                    .map_err(|err| JsValue::from_str(&err.to_string()))
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                self.rounds += 1;
                self.pending = missing.into_inner();
                self.requested_blocks()
            }
            Err(err) => {
                self.clear_fresh();
                Err(JsValue::from_str(&err.to_string()))
            }
        }
    }
}

/// WebAssembly wrapper around `MatchEngine`.
#[wasm_bindgen]
pub struct WasmMatchEngine {
    inner: MatchEngine,
}

#[wasm_bindgen]
impl WasmMatchEngine {
    #[wasm_bindgen(constructor)]
    pub fn new(bytes: Vec<u8>) -> Result<WasmMatchEngine, JsValue> {
        MatchGraph::decode_owned(bytes)
            .map(|graph| Self {
                inner: MatchEngine { graph },
            })
            .map_err(|err| JsValue::from_str(&err.to_string()))
    }

    pub fn summary_json(&self) -> Result<String, JsValue> {
        self.inner
            .summary_json()
            .map_err(|err| JsValue::from_str(&err))
    }

    pub fn match_geojson(
        &self,
        geojson: &str,
        preset_toml: Option<String>,
        diagnostic_allow_violations: bool,
        trace: bool,
        timezone: Option<String>,
    ) -> Result<String, JsValue> {
        let result = self
            .inner
            .match_geojson(
                geojson,
                preset_toml.as_deref(),
                diagnostic_allow_violations,
                trace,
                timezone,
            )
            .map_err(|err| JsValue::from_str(&format!("input: {err}")))?;
        serde_json::to_string(&result).map_err(|err| JsValue::from_str(&format!("internal: {err}")))
    }
}

/// Assemble an OMG archive directly in WASM while the producer streams chunks.
#[wasm_bindgen]
pub struct WasmMatchTileBytes {
    size: usize,
    bytes: Vec<u8>,
}

#[wasm_bindgen]
impl WasmMatchTileBytes {
    #[wasm_bindgen(constructor)]
    pub fn new(size: usize) -> Result<Self, JsValue> {
        const MAX_TILE_SIZE: usize = 32 * 1024 * 1024;
        if !(1..=MAX_TILE_SIZE).contains(&size) {
            return Err(JsValue::from_str("invalid match tile size"));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| JsValue::from_str("could not allocate match tile bytes"))?;
        Ok(Self { size, bytes })
    }

    pub fn append(&mut self, bytes: &[u8]) -> Result<(), JsValue> {
        if bytes.len() > self.size - self.bytes.len() {
            return Err(JsValue::from_str("match tile exceeds expected size"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    pub fn open(self) -> Result<WasmMatchEngine, JsValue> {
        if self.bytes.len() != self.size {
            return Err(JsValue::from_str("incomplete match tile"));
        }
        WasmMatchEngine::new(self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use overture_schema::{Attribution, Feature, parse_fixtures};
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    const OVERTURE: &str = include_str!("../../../bins/shirube/tests/fixtures/overture.jsonl");
    const LINE: &str = include_str!("../../../bins/shirube/tests/fixtures/line.geojson");

    fn features() -> Vec<Feature> {
        parse_fixtures(OVERTURE).expect("parse synthetic Overture records")
    }

    fn build_v3_fixture() -> Vec<u8> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("shirube-wasm-{}-{id}.ogx", std::process::id()));
        geo_builder::build(&path, &features(), "synthetic", Profile::Unified).unwrap();
        let bytes = fs::read(&path);
        fs::remove_file(path).unwrap();
        bytes.unwrap()
    }

    fn v2_fixture() -> GeoArchive {
        use serde_json::{Value, json};

        let mut bytes = vec![0; OGX_HEADER_LEN as usize];
        let mut append = |data: Value| {
            let (compressed, expanded) = geo_core::encode(&data).unwrap();
            let block = BlockRef {
                offset: bytes.len() as u64,
                compressed: compressed.len() as u32,
                expanded,
            };
            bytes.extend(compressed);
            block
        };
        let summary = json!({
            "id":"legacy-place","name":"センター","kind":"place","point":[139.7015,35.6895],
            "operating_status":null
        });
        let document = append(json!({
            "summary":summary,"source_release":"synthetic-v2","confidence":null,
            "raw_address":null,"admin_hierarchy":[],"precision":"point"
        }));
        let posting = append(json!([{
            "document":document,"point":[139.7015,35.6895],"terms":[0],"score":10
        }]));
        let terms = append(json!([["センター",{
            "id":0,"count":1,"blocks":[{"block":posting,"max_score":10}]
        }]]));
        let summaries = append(json!([["セン", [[10, summary]]]]));
        let search = append(json!({"chunks":[["センター",terms]]}));
        let inline = append(json!([["セン", summaries]]));
        let manifest = append(json!({
            "format_version":2,"profile":"unified","release_id":"synthetic-v2","sections":[{
                "kind":"unified","attribution":Attribution::collect("synthetic-v2",[]),
                "index":{"search":search,"inline":inline},
                "offsets":[OGX_HEADER_LEN, inline.offset + u64::from(inline.compressed)]
            }]
        }));
        bytes[..4].copy_from_slice(b"OGX\0");
        bytes[4..8].copy_from_slice(&2_u32.to_le_bytes());
        bytes[8..24].copy_from_slice(&manifest.to_le_bytes());
        GeoArchive::from_bytes(bytes).unwrap()
    }

    fn v3_fixture(base: u64) -> (Header, Vec<(BlockRef, Vec<u8>)>) {
        use serde_json::json;

        let mut blocks = Vec::new();
        let mut offset = base;
        let mut append = |data: serde_json::Value| {
            let (bytes, expanded) = geo_core::encode(&data).unwrap();
            let block = BlockRef {
                offset,
                compressed: bytes.len() as u32,
                expanded,
            };
            offset += u64::from(block.compressed);
            blocks.push((block, bytes));
            block
        };
        let document = append(json!({
            "summary":{"id":"example","name":"札幌市","kind":"division","point":[141.3,43.1],"operating_status":null},
            "source_release":"example","confidence":null,"raw_address":null,"admin_hierarchy":[],"precision":"point"
        }));
        let names = append(json!([[
            format!("1/{}", geo_core::key(["札幌市", "example", "0"])),
            [document, "札幌市", null, "primary", null, 0, 100]
        ]]));
        let empty = append(json!([]));
        let end = empty.offset + u64::from(empty.compressed);
        let manifest = append(json!({
            "format_version":3,"normalizer_version":1,"country_filter":"JP","taxonomy_version":"example",
            "profile":"unified","release_id":"example","sections":[{
                "kind":"unified","attribution":Attribution::collect("example",[]),"offsets":[base,end],
                "index":{"search":empty,"inline":empty,"names":{"root":names,"height":0},
                    "admin":{"root":empty,"height":0},"address":{"root":empty,"height":0},
                    "grams":{"root":empty,"height":0},"categories":{"root":empty,"height":0},
                    "label_slugs":{},"spatial_roots":{}}
            }]
        }));
        (
            Header {
                version: 3,
                manifest,
            },
            blocks,
        )
    }

    #[test]
    fn v3_full_and_range_read_identical_results_above_four_gib() {
        let (header, blocks) = v3_fixture(OGX_HEADER_LEN);
        let mut bytes = b"OGX\0".to_vec();
        bytes.extend(header.version.to_le_bytes());
        bytes.extend(header.manifest.to_le_bytes());
        for (_, block) in blocks {
            bytes.extend(block);
        }
        let full = GeoArchive::from_bytes(bytes).unwrap();
        let full_hits = full.search("札幌市", None, None).unwrap().hits;
        assert_eq!(full_hits[0].summary.id, "example");

        let (header, blocks) = v3_fixture((1_u64 << 32) + OGX_HEADER_LEN);
        let length = header.manifest.offset + u64::from(header.manifest.compressed);
        let mut archive = WasmRangeGeoArchive::new(
            length as f64,
            &serde_json::to_string(&header).unwrap(),
            blocks.last().unwrap().1.clone(),
        )
        .unwrap();
        let blocks: HashMap<_, _> = blocks.into_iter().collect();
        for _ in 0..=5 {
            let step: serde_json::Value =
                serde_json::from_str(&archive.step_search("札幌市", None, None, true).unwrap())
                    .unwrap();
            if step["done"] == true {
                let result: SearchResult = serde_json::from_value(step["result"].clone()).unwrap();
                assert_eq!(result.hits, full_hits);
                assert!(result.meta.io.physical_reads <= 20);
                return;
            }
            let pending: Vec<BlockRef> = serde_json::from_value(step["need"].clone()).unwrap();
            for block in pending {
                assert!(block.offset > u64::from(u32::MAX));
                archive
                    .put_block(
                        block.offset as f64,
                        block.compressed,
                        block.expanded,
                        blocks[&block].clone(),
                    )
                    .unwrap();
            }
        }
        panic!("range search did not finish within five stages");
    }

    #[test]
    fn synthetic_ogx_autocomplete_and_search() {
        let archive = GeoArchive::from_bytes(build_v3_fixture()).expect("open synthetic OGX");
        let manifest: Manifest = serde_json::from_str(&archive.manifest_json().unwrap()).unwrap();
        assert_eq!(manifest.format_version, 3);
        assert_eq!(manifest.release_id, "synthetic");
        assert_eq!(manifest.sections.len(), 1);

        let auto = archive.autocomplete("セン").unwrap();
        assert_eq!(auto.hits[0].summary.id, "fixture-place");
        assert_eq!(auto.meta.io.document_reads, 0);
        let search = archive.search("センター北三号店", None, None).unwrap();
        assert_eq!(search.hits[0].summary.id, "fixture-place");
        let focused = archive
            .search("bakery", Some(139.7015), Some(35.6895))
            .unwrap();
        assert_eq!(focused.hits[0].summary.id, "fixture-place");
    }

    #[test]
    fn synthetic_omg_matches_fixture_road() {
        let transport = transport_ir::build("synthetic", &features()).unwrap();
        let graph = match_builder::build(transport, None);
        let engine =
            MatchEngine::from_bytes(&graph.encode().unwrap()).expect("decode synthetic OMG");

        let summary: MatchGraphSummary =
            serde_json::from_str(&engine.summary_json().unwrap()).unwrap();
        assert_eq!(summary.release_id, "synthetic");
        assert!(summary.node_count > 0);
        assert!(summary.edge_count > 0);
        assert!(summary.original_count > 0);

        let result = engine
            .match_geojson(LINE, None, false, false, None)
            .unwrap();
        assert!(
            result
                .intervals
                .iter()
                .any(|interval| interval.gers_id == "fixture-road")
        );
    }

    #[test]
    fn rejects_invalid_ogx_and_partial_focus() {
        assert!(GeoArchive::from_bytes(b"NOT_OGX".to_vec()).is_err());
        let archive = GeoArchive::from_bytes(build_v3_fixture()).unwrap();
        assert!(archive.search("センター", Some(139.7), None).is_err());
    }

    #[test]
    fn synthetic_v2_reads_short_completions_and_search_results() {
        let archive = v2_fixture();
        assert_eq!(archive.manifest().format_version, 2);
        let auto = archive.autocomplete("セン").unwrap();
        assert_eq!(auto.hits[0].summary.id, "legacy-place");
        assert_eq!(auto.meta.io.document_reads, 0);
        let search = archive.search("センター", None, None).unwrap();
        assert_eq!(search.hits[0].summary.id, "legacy-place");
        let focused = archive
            .search("センター", Some(139.7015), Some(35.6895))
            .unwrap();
        assert_eq!(focused.hits[0].summary.id, "legacy-place");
        assert!(archive.search("センター", Some(139.7015), None).is_err());
    }

    #[test]
    fn rejects_invalid_block_supply_and_clears_pending_query() {
        let (header, blocks) = v3_fixture(OGX_HEADER_LEN);
        let length = header.manifest.offset + u64::from(header.manifest.compressed);
        let mut archive = WasmRangeGeoArchive::new(
            length as f64,
            &serde_json::to_string(&header).unwrap(),
            blocks.last().unwrap().1.clone(),
        )
        .unwrap();

        for (offset, compressed, expanded, size) in [
            (f64::NAN, 1, 1, 1),
            (f64::INFINITY, 1, 1, 1),
            (24.5, 1, 1, 1),
            (23.0, 1, 1, 1),
            (MAX_JS_INTEGER as f64 + 1.0, 1, 1, 1),
            (24.0, 0, 1, 0),
            (24.0, 1, 0, 1),
            (24.0, 2, 1, 1),
            (24.0, 1, 1, 1),
        ] {
            let step = archive.step_search("札幌市", None, None, true).unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&step).unwrap()["done"],
                false
            );
            assert!(
                archive
                    .supply_block(offset, compressed, expanded, vec![0; size])
                    .is_err()
            );
            assert!(archive.pending.is_empty());
            assert!(archive.fresh.is_empty());
            assert!(archive.query.is_none());
        }
    }
}
