use crate::lexicon::{exact, prefixed_rows, validate_keys};
use crate::{BlockKind, BlockRef, BlockStore, ChunkDirectory, IoBudget, IoUsage, LexicalChunk};
use geo_text_norm::{
    AddressHypothesis, AddressPart, AddressQuery, PlaceNotation, TownDictionary, normalize,
    normalize_address_number, parse_address_with_notation,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

pub const INLINE_K: usize = 15;
pub const SHORT_BLOCK_LIMIT: usize = 128 * 1024;
pub const INLINE_DIR_TRANSFER_LIMIT: usize = 1024 * 1024;
pub const INLINE_DIR_EXPANDED_LIMIT: usize = 4096 * 1024;
pub const SEARCH_DIR_TRANSFER_LIMIT: usize = 2048 * 1024;
pub const SEARCH_DIR_EXPANDED_LIMIT: usize = 4096 * 1024;
pub const POSTING_EXPANDED_LIMIT: usize = 512 * 1024;
pub const DOCUMENT_TRANSFER_LIMIT: usize = 16 * 1024;
pub const DOCUMENT_EXPANDED_LIMIT: usize = 32 * 1024;
const STAGE_ONE_LIMIT: usize = 100;
const SEARCH_LIMIT: usize = 10;
pub const V3_SEARCH_STAGES: usize = 8;

pub type TownChunk = Vec<(String, Vec<geo_text_norm::Town>)>;

pub fn town_prefix_key(text: &str) -> String {
    text.chars().take(2).collect()
}

pub fn town_prefix_keys(text: &str) -> Vec<String> {
    let normalized = normalize(text);
    let mut keys = Vec::new();
    let mut chars = normalized.chars();
    if let Some(first) = chars.next() {
        let one: String = std::iter::once(first).collect();
        keys.push(one.clone());
        if let Some(second) = chars.next() {
            let mut two = one;
            two.push(second);
            keys.push(two);
        }
    }
    keys
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub point: [f64; 2],
    pub operating_status: Option<String>,
    #[serde(flatten)]
    pub entity: EntitySummary,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct EntitySummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub representative_method: Option<RepresentativeMethod>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RepresentativeMethod {
    DivisionPoint,
    DivisionPointNoLand,
    DivisionLandSurface,
    StreetRepresentative,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct DocumentDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_point: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub land_bbox: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub representative_method: Option<RepresentativeMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parent_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub street_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub categories: BTreeMap<String, u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_datasets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_evidence: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Document {
    pub summary: Summary,
    pub source_release: String,
    pub confidence: Option<f64>,
    pub raw_address: Option<serde_json::Value>,
    pub admin_hierarchy: Vec<String>,
    pub precision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_group: Option<String>,
    #[serde(flatten)]
    pub details: DocumentDetails,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Posting {
    pub document: BlockRef,
    pub point: [f64; 2],
    pub terms: Vec<u32>,
    pub score: i32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct PostingBlock {
    pub block: BlockRef,
    pub max_score: i32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Lexeme {
    pub id: u32,
    pub count: usize,
    pub blocks: Vec<PostingBlock>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Directory {
    pub chunks: ChunkDirectory,
    #[serde(default)]
    pub dictionary: TownDictionary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub towns: Option<BlockRef>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct IndexRefs {
    pub search: BlockRef,
    pub inline: BlockRef,
    #[serde(flatten)]
    pub v3: Option<crate::V3Roots>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Hit {
    pub summary: Summary,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<Document>,
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub match_info: Option<MatchInfo>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct MatchInfo {
    pub level: MatchLevel,
    pub relation: MatchRelation,
    pub unmatched_tail: String,
    pub point_source: PointSource,
    pub postcode_status: PostcodeStatus,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchLevel {
    Prefecture,
    County,
    Municipality,
    Ward,
    Town,
    Chome,
    Block,
    HouseNumber,
    Unit,
    Poi,
    Category,
    Suggestion,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchRelation {
    Exact,
    Parent,
    Prefix,
    Related,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PointSource {
    DivisionPoint,
    DivisionLandSurface,
    AddressPoint,
    SampledStreetPoint,
    StreetRepresentative,
    PlacePoint,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PostcodeStatus {
    Absent,
    Verified,
    Unverified,
    Conflict,
}

impl MatchInfo {
    fn is_structured(&self) -> bool {
        !matches!(
            self.level,
            MatchLevel::Poi | MatchLevel::Category | MatchLevel::Suggestion
        )
    }

    fn suggestion(summary: &Summary) -> Self {
        Self {
            level: MatchLevel::Suggestion,
            relation: MatchRelation::Prefix,
            unmatched_tail: String::new(),
            point_source: point_source(summary),
            postcode_status: PostcodeStatus::Absent,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct SearchMeta {
    pub truncated: bool,
    pub io: IoUsage,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct SearchResult {
    pub hits: Vec<Hit>,
    pub meta: SearchMeta,
}

pub struct GeoIndex<S> {
    store: S,
    sections: Vec<IndexRefs>,
    ranges: Vec<[u64; 2]>,
    notation: PlaceNotation,
}

enum Query<'a> {
    Forward(&'a str),
    Prefix(&'a str),
}

impl<S: BlockStore> GeoIndex<S> {
    pub fn new(store: S, sections: Vec<IndexRefs>) -> Self {
        Self {
            store,
            sections,
            ranges: Vec::new(),
            notation: PlaceNotation::FoldKe,
        }
    }

    pub fn with_ranges(mut self, ranges: Vec<[u64; 2]>) -> Self {
        self.ranges = ranges;
        self
    }

    pub fn with_normalizer_version(mut self, version: Option<u32>) -> Self {
        self.notation = if version == Some(1) {
            PlaceNotation::Legacy
        } else {
            PlaceNotation::FoldKe
        };
        self
    }

    pub fn search(&self, query: &str, focus: Option<[f64; 2]>) -> io::Result<SearchResult> {
        if focus.is_some_and(|[lon, lat]| {
            !(-180.0..=180.0).contains(&lon) || !(-90.0..=90.0).contains(&lat)
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid focus coordinates",
            ));
        }
        if self.sections.iter().any(|s| s.v3.is_some()) {
            return self.collect_v3(query, focus, false);
        }
        self.collect(Query::Forward(query), focus)
    }

    pub fn autocomplete(&self, query: &str) -> io::Result<SearchResult> {
        let is_v3 = self.sections.iter().any(|s| s.v3.is_some());
        let prefix = if is_v3 {
            reading_key_with_notation(query, self.notation)
        } else {
            normalize(query)
        };
        if prefix.is_empty() {
            return Ok(SearchResult::default());
        }
        if prefix.chars().count() > 3 {
            return if is_v3 {
                self.collect_v3(query, None, true)
            } else {
                self.collect(Query::Prefix(&prefix), None)
            };
        }
        let mut budget = IoBudget::new(
            2 * self.sections.len(),
            INLINE_DIR_TRANSFER_LIMIT + SHORT_BLOCK_LIMIT,
            INLINE_DIR_EXPANDED_LIMIT + 4 * 1024 * 1024,
            2,
        );
        budget.sections(&self.ranges);
        let inline_dirs = unique(self.sections.iter().map(|s| s.inline));
        budget.prefetch(&self.store, &inline_dirs, BlockKind::Directory, 1)?;
        let mut hits = Vec::new();
        let mut truncated = false;
        let mut dirs = Vec::new();
        for root in inline_dirs {
            let Some(directory): Option<ChunkDirectory> =
                budget.read(&self.store, root, BlockKind::Directory, 1)?
            else {
                truncated = true;
                continue;
            };
            directory.validate()?;
            if let Some(block) = directory.block_for(&prefix) {
                budget.child(root, block, SHORT_BLOCK_LIMIT)?;
                dirs.push(block);
            }
        }
        let dirs = unique(dirs);
        budget.prefetch(&self.store, &dirs, BlockKind::Index, 2)?;
        for block in dirs {
            let Some(items): Option<Vec<(String, Vec<(i32, Summary)>)>> =
                budget.read(&self.store, block, BlockKind::Index, 2)?
            else {
                truncated = true;
                continue;
            };
            validate_keys(&items)?;
            let Some(items) = exact(&items, &prefix) else {
                continue;
            };
            if items
                .iter()
                .any(|(_, summary)| !crate::valid_point(summary.point))
            {
                return Err(crate::invalid("invalid OGX summary point"));
            }
            hits.extend(items.iter().cloned().map(|(score, summary)| Hit {
                match_info: Some(MatchInfo::suggestion(&summary)),
                summary,
                score: f64::from(score),
                document: None,
            }));
        }
        if is_v3 {
            for hit in &mut hits {
                hit.score /= 1_000.0;
            }
            let intent = PlaceIntent::new(&prefix, false);
            rerank_v3_hits(&mut hits, query, &intent, None, self.notation);
        } else {
            order_hits(&mut hits);
        }
        hits.truncate(INLINE_K);
        Ok(SearchResult {
            hits,
            meta: SearchMeta {
                truncated,
                io: budget.usage(),
            },
        })
    }

    fn collect(&self, query: Query<'_>, focus: Option<[f64; 2]>) -> io::Result<SearchResult> {
        let text = match query {
            Query::Forward(text) | Query::Prefix(text) => text,
        };
        let phrase = normalize(text);
        if phrase.is_empty() {
            return Ok(SearchResult::default());
        }
        let forward = matches!(query, Query::Forward(_));
        let notation = PlaceNotation::Legacy;
        let mut parsed = parse_address_with_notation(text, &TownDictionary::default(), notation);
        let intent = PlaceIntent::new(&phrase, focus.is_some());
        let mut budget = IoBudget::new(20, 4 * 1024 * 1024, 12 * 1024 * 1024, 5);
        budget.sections(&self.ranges);
        let mut truncated = false;
        let roots: Vec<_> = self.sections.iter().map(|s| s.search).collect();
        budget.prefetch(&self.store, &roots, BlockKind::Directory, 1)?;
        let mut directories = Vec::new();
        for root in unique(roots) {
            match budget.read::<Directory>(&self.store, root, BlockKind::Directory, 1)? {
                Some(directory) => {
                    directory.chunks.validate()?;
                    for block in directory
                        .chunks
                        .0
                        .iter()
                        .map(|(_, b)| *b)
                        .chain(directory.towns)
                    {
                        budget.child(root, block, crate::MAX_EXPANDED_BLOCK)?;
                    }
                    directories.push(directory);
                }
                None => truncated = true,
            }
        }

        if forward {
            let dictionary =
                self.query_dictionary(&directories, text, &parsed, &mut budget, &mut truncated)?;
            if !dictionary.entries().is_empty() {
                parsed = parse_address_with_notation(text, &dictionary, notation);
            }
        } else {
            parsed.hypotheses.clear();
        }

        let numbered = parsed.hypotheses.iter().any(|item| item.number.is_some());
        let qualified = parsed.hypotheses.iter().any(|item| item.parents.len() > 1);
        let street_query = parsed.hypotheses.iter().any(|item| item.street.is_some());
        // Numbered queries can reject candidates using posting terms. Reserve more
        // documents for town queries, which need several real points to sample.
        let mut budgeted_documents = if numbered {
            3
        } else if street_query {
            6
        } else {
            SEARCH_LIMIT
        };
        while !budget.reserve_documents(budgeted_documents) {
            budgeted_documents -= 1;
        }
        budget.reserve_posting(true);
        let lookups = search_lookups(&phrase, &parsed, &intent, forward);
        let mut block_requests = unique(lookups.iter().flat_map(|(key, prefix)| {
            directories.iter().flat_map(move |dir| {
                if *prefix {
                    dir.chunks.blocks_for_prefix(key).collect::<Vec<_>>()
                } else {
                    dir.chunks.block_for(key).into_iter().collect()
                }
            })
        }));
        if street_query {
            // Keep room for multiple posting pages after term discovery.
            let limit = if numbered { 8 } else { 6 };
            truncated |= block_requests.len() > limit;
            block_requests.truncate(limit);
        }
        budget.prefetch(&self.store, &block_requests, BlockKind::Directory, 2)?;
        let mut chunks = BTreeMap::new();
        for block in block_requests {
            if let Some(chunk) = self.lexical_chunk(&mut budget, block)? {
                chunks.insert(block, chunk);
            } else {
                truncated = true;
            }
        }

        let mut plans = BTreeMap::new();
        for dir in &directories {
            let lexicon = QueryLexicon {
                directory: &dir.chunks,
                chunks: &chunks,
            };
            plan_search(
                &lexicon,
                &parsed,
                &phrase,
                &intent,
                forward,
                &mut plans,
                &mut truncated,
            );
        }
        budget.reserve_posting(false);
        let mut blocks: Vec<_> = plans.keys().copied().collect();
        blocks.sort_by_key(|block| (plans[block].priority, *block));
        budget.prefetch(&self.store, &blocks, BlockKind::Index, 3)?;

        let mut candidates = BTreeMap::<BlockRef, Candidate>::new();
        for block in blocks {
            let Some(postings): Option<Vec<Posting>> =
                budget.read(&self.store, block, BlockKind::Index, 3)?
            else {
                truncated = true;
                continue;
            };
            for posting in postings {
                budget.child(block, posting.document, DOCUMENT_EXPANDED_LIMIT)?;
                if !crate::valid_point(posting.point) {
                    return Err(crate::invalid("invalid OGX posting point"));
                }
                for clause in &plans[&block].clauses {
                    if clause
                        .terms
                        .iter()
                        .all(|term| posting.terms.binary_search(term).is_ok())
                    {
                        let candidate = candidates
                            .entry(posting.document)
                            .or_insert_with(|| Candidate::new(posting.point));
                        candidate.record(clause, &posting);
                    }
                }
            }
        }

        let (ranked, narrowed) = rank_candidates(candidates, focus, &intent, budgeted_documents);
        truncated |= narrowed;
        let doc_blocks: Vec<_> = ranked
            .iter()
            .take(budgeted_documents)
            .map(|(block, _, _)| *block)
            .collect();
        budget.prefetch(&self.store, &doc_blocks, BlockKind::Document, 4)?;
        let mut hits = Vec::new();
        let mut samples = BTreeMap::<_, Vec<_>>::new();
        for (block, score, candidate) in ranked.into_iter().take(budgeted_documents) {
            let Some(document): Option<Document> =
                budget.read(&self.store, block, BlockKind::Document, 4)?
            else {
                truncated = true;
                continue;
            };
            validate_document(&document)?;
            if let Some((info, authority)) = verify_address(&document, &parsed, text, notation) {
                let sample = (info.point_source == PointSource::SampledStreetPoint)
                    .then_some(document.raw_address.as_ref())
                    .flatten();
                let mut summary = document.summary.clone();
                let group = sample.map(|raw| {
                    summary.name = address_street_label(raw);
                    (raw["address_levels"].to_string(), raw["street"].to_string())
                });
                let hit = Hit {
                    summary,
                    score: score + authority,
                    document: Some(document),
                    match_info: Some(info),
                };
                if let Some(group) = group {
                    samples.entry(group).or_default().push(hit);
                } else {
                    hits.push(hit);
                }
            } else if let Some(name_score) = candidate.name_score
                && (!(numbered || qualified || intent.authority.is_some())
                    || document.summary.kind == "place")
            {
                let match_info = name_match(&document, &phrase, &intent, &candidate, forward);
                hits.push(Hit {
                    summary: document.summary.clone(),
                    score: name_score as f64
                        + candidate.spatial
                        + focus.map_or(0.0, |center| position_bonus(center, candidate.point)),
                    document: Some(document),
                    match_info,
                });
            }
        }
        for group in samples.values_mut() {
            let distance_sum = |hit: &Hit| {
                group
                    .iter()
                    .map(|other| haversine_km(hit.summary.point, other.summary.point))
                    .sum::<f64>()
            };
            if let Some(index) = (0..group.len()).min_by(|&a, &b| {
                distance_sum(&group[a])
                    .total_cmp(&distance_sum(&group[b]))
                    .then_with(|| group[a].summary.id.cmp(&group[b].summary.id))
            }) {
                hits.push(group.swap_remove(index));
            }
        }

        if self.sections.len() == 2 {
            boost_administrative_matches(&mut hits);
        }
        rerank_hits(&mut hits, text);
        if forward && intent.authority.is_some() {
            rank_venue_hits(&mut hits);
        }
        if forward
            && (numbered || qualified)
            && hits.iter().any(|hit| {
                hit.match_info
                    .as_ref()
                    .is_some_and(MatchInfo::is_structured)
            })
        {
            hits.retain(|hit| {
                hit.match_info
                    .as_ref()
                    .is_some_and(MatchInfo::is_structured)
            });
        }
        Ok(SearchResult {
            hits,
            meta: SearchMeta {
                truncated,
                io: budget.usage(),
            },
        })
    }

    fn query_dictionary(
        &self,
        directories: &[Directory],
        text: &str,
        parsed: &AddressQuery,
        budget: &mut IoBudget,
        truncated: &mut bool,
    ) -> io::Result<TownDictionary> {
        let mut entries = Vec::new();
        // The nationwide buckets are only needed for a street without an admin prefix.
        let unqualified = parsed.hypotheses.is_empty()
            && text
                .chars()
                .any(|ch| ch.is_ascii_digit() || ('０'..='９').contains(&ch));
        for directory in directories {
            entries.extend(directory.dictionary.entries().iter().cloned());
        }
        if unqualified {
            let keys = town_prefix_keys(text);
            let roots = unique(directories.iter().filter_map(|dir| dir.towns));
            budget.prefetch(&self.store, &roots, BlockKind::Directory, 2)?;
            let mut buckets = Vec::new();
            for root in roots {
                if let Some(towns) =
                    budget.read::<ChunkDirectory>(&self.store, root, BlockKind::Directory, 2)?
                {
                    towns.validate()?;
                    for (_, block) in &towns.0 {
                        budget.child(root, *block, crate::MAX_EXPANDED_BLOCK)?;
                    }
                    buckets.extend(keys.iter().filter_map(|key| towns.block_for(key)));
                } else {
                    *truncated = true;
                }
            }
            let buckets = unique(buckets);
            budget.prefetch(&self.store, &buckets, BlockKind::Directory, 2)?;
            for bucket in buckets {
                if let Some(chunk) =
                    budget.read::<TownChunk>(&self.store, bucket, BlockKind::Directory, 2)?
                {
                    validate_keys(&chunk)?;
                    for key in &keys {
                        if let Some(towns) = exact(&chunk, key) {
                            entries.extend(towns.iter().cloned());
                        }
                    }
                } else {
                    *truncated = true;
                }
            }
        }
        Ok(TownDictionary::new(entries))
    }

    fn lexical_chunk(
        &self,
        budget: &mut IoBudget,
        block: BlockRef,
    ) -> io::Result<Option<LexicalChunk>> {
        let chunk: Option<LexicalChunk> =
            budget.read(&self.store, block, BlockKind::Directory, 2)?;
        if let Some(chunk) = &chunk {
            validate_keys(chunk)?;
            for posting in chunk.iter().flat_map(|(_, term)| &term.blocks) {
                budget.child(block, posting.block, crate::MAX_EXPANDED_BLOCK)?;
            }
        }
        Ok(chunk)
    }
}

fn boost_administrative_matches(hits: &mut [Hit]) {
    let areas: std::collections::BTreeSet<_> = hits
        .iter()
        .filter(|hit| hit.summary.kind == "division")
        .map(|hit| normalize(&hit.summary.name))
        .collect();
    if areas.is_empty() {
        return;
    }
    for hit in hits.iter_mut().filter(|hit| hit.summary.kind != "division") {
        let Some(address) = hit
            .document
            .as_ref()
            .and_then(|doc| doc.raw_address.as_ref())
        else {
            continue;
        };
        let matching = |value: &serde_json::Value| {
            value
                .as_str()
                .is_some_and(|name| areas.contains(&normalize(name)))
        };
        let found = if let Some(addresses) = address.as_array() {
            addresses
                .iter()
                .any(|address| matching(&address["locality"]) || matching(&address["region"]))
        } else {
            matching(&address["postal_city"])
                || address["address_levels"]
                    .as_array()
                    .is_some_and(|levels| levels.iter().any(|level| matching(&level["value"])))
        };
        if found {
            hit.score += 6.0;
        }
    }
    order_hits(hits);
}

fn unique<T: Copy + Ord>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut seen = BTreeSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(*item))
        .collect()
}

struct QueryLexicon<'a> {
    directory: &'a ChunkDirectory,
    chunks: &'a BTreeMap<BlockRef, LexicalChunk>,
}

impl<'a> QueryLexicon<'a> {
    fn exact(&self, key: &str) -> Option<&'a Lexeme> {
        exact(self.chunks.get(&self.directory.block_for(key)?)?, key)
    }

    fn prefixed(&self, key: &'a str) -> impl Iterator<Item = &'a (String, Lexeme)> {
        self.directory
            .blocks_for_prefix(key)
            .filter_map(|block| self.chunks.get(&block))
            .flat_map(move |chunk| prefixed_rows(chunk, key))
    }
}

#[derive(Clone, Copy)]
enum Evidence {
    Address,
    Name { core: bool, authority: Option<u32> },
}

struct Clause {
    terms: Vec<u32>,
    parents: Vec<Vec<u32>>,
    bonus: i64,
    evidence: Evidence,
}

type PostingPriority = (u8, usize, usize, std::cmp::Reverse<i32>);

struct Plan {
    priority: PostingPriority,
    clauses: Vec<Clause>,
}

fn add_plan(
    plans: &mut BTreeMap<BlockRef, Plan>,
    mut entries: Vec<&Lexeme>,
    clause: Clause,
    tier: u8,
    truncated: &mut bool,
) {
    entries.sort_by_key(|entry| (entry.count, entry.id));
    entries.dedup_by_key(|entry| entry.id);
    let Some((rarest, others)) = entries.split_first() else {
        return;
    };
    if rarest.count > rarest.blocks.len() * 64 {
        *truncated = true;
    }
    let clause = Clause {
        terms: others.iter().map(|entry| entry.id).collect(),
        ..clause
    };
    for (page, posting) in rarest.blocks.iter().enumerate() {
        let priority = (
            tier,
            if matches!(clause.evidence, Evidence::Address) {
                page / 3
            } else {
                0
            },
            if matches!(clause.evidence, Evidence::Address) {
                rarest.count
            } else {
                0
            },
            std::cmp::Reverse(posting.max_score),
        );
        let plan = plans.entry(posting.block).or_insert_with(|| Plan {
            priority,
            clauses: Vec::new(),
        });
        plan.priority = plan.priority.min(priority);
        plan.clauses.push(Clause {
            terms: clause.terms.clone(),
            parents: clause.parents.clone(),
            ..clause
        });
    }
}

fn hiragana_key(text: &str) -> Option<String> {
    let key = text
        .chars()
        .map(|ch| {
            if ('ァ'..='ヶ').contains(&ch) {
                char::from_u32(ch as u32 - 0x60).unwrap_or(ch)
            } else {
                ch
            }
        })
        .collect::<String>();
    (key != text).then_some(key)
}

fn search_lookups(
    phrase: &str,
    parsed: &AddressQuery,
    intent: &PlaceIntent<'_>,
    forward: bool,
) -> Vec<(String, bool)> {
    if !forward {
        return vec![(phrase.to_owned(), true)];
    }
    let mut keys = Vec::new();
    // Number keys first so a less likely street split cannot exhaust the lexicon budget.
    for item in &parsed.hypotheses {
        if let Some(number) = &item.number {
            keys.push((number.index_key.clone(), false));
        }
    }
    for item in parsed.hypotheses.iter().filter(|item| !item.alias) {
        if let Some(street) = &item.street {
            keys.push((street.key.clone(), item.street_prefix));
        } else if let Some(parent) = item.parents.last() {
            keys.push((parent.key.clone(), false));
        }
        if let [.., parent, last] = item.parents.as_slice() {
            keys.push((format!("{}{}", parent.key, last.key), false));
        }
    }
    for street in parsed
        .hypotheses
        .iter()
        .filter(|item| item.alias)
        .filter_map(|item| item.street.as_ref())
    {
        keys.push((street.key.clone(), false));
    }
    keys.push((phrase.to_owned(), false));
    if parsed.hypotheses.is_empty() {
        if phrase.chars().count() >= 2 {
            keys.push((phrase.to_owned(), true));
        }
        keys.extend(intent.category_keys().map(|key| (key.to_owned(), false)));
        if intent.authority.is_some() && intent.core != phrase {
            keys.push((intent.core.to_owned(), true));
        }
    }
    for item in &parsed.hypotheses {
        for parents in item.parents.windows(2).rev() {
            keys.push((format!("{}{}", parents[0].key, parents[1].key), false));
        }
        keys.extend(
            item.parents
                .iter()
                .rev()
                .map(|part| (part.key.clone(), false)),
        );
        if let Some(number) = &item.number
            && number.part.key != number.index_key
        {
            keys.push((number.part.key.clone(), false));
        }
    }
    keys.extend(
        phrase
            .split_whitespace()
            .map(|token| (token.to_owned(), false)),
    );
    if let Some(kana) = hiragana_key(phrase) {
        keys.push((kana, false));
    }
    let mut seen = BTreeSet::new();
    keys.retain(|item| seen.insert(item.clone()));
    keys
}

fn plan_search(
    lexicon: &QueryLexicon<'_>,
    parsed: &AddressQuery,
    phrase: &str,
    intent: &PlaceIntent<'_>,
    forward: bool,
    plans: &mut BTreeMap<BlockRef, Plan>,
    truncated: &mut bool,
) {
    let mut name_plan = |entries, bonus, tier, core| {
        add_plan(
            plans,
            entries,
            Clause {
                terms: Vec::new(),
                parents: Vec::new(),
                bonus,
                evidence: Evidence::Name {
                    core,
                    authority: intent
                        .authority
                        .and_then(|key| lexicon.exact(key))
                        .map(|entry| entry.id),
                },
            },
            tier,
            truncated,
        );
    };
    if !forward {
        for (key, lexeme) in lexicon.prefixed(phrase) {
            name_plan(vec![lexeme], if key == phrase { 2 } else { 0 }, 0, false);
        }
        return;
    }
    if let Some(entry) = lexicon.exact(phrase) {
        name_plan(
            vec![entry],
            if phrase.contains(' ') { 5 } else { 0 },
            1,
            intent.category.is_none(),
        );
    }
    if phrase.contains(' ')
        && let Some(words) = phrase
            .split_whitespace()
            .map(|key| lexicon.exact(key))
            .collect::<Option<Vec<_>>>()
    {
        let bonus = 5 * words.len().saturating_sub(1) as i64;
        name_plan(words, bonus, 1, intent.category.is_none());
    }
    for key in intent.category_keys() {
        if intent.category.is_some()
            && let Some(entry) = lexicon.exact(key)
        {
            name_plan(vec![entry], 0, 1, false);
        }
    }
    if parsed.hypotheses.is_empty() && intent.category.is_none() && phrase.chars().count() >= 2 {
        for (_, entry) in lexicon.prefixed(phrase).filter(|(key, _)| key != phrase) {
            name_plan(vec![entry], -3, 2, true);
        }
        if let Some(category) = intent.authority.and_then(|key| lexicon.exact(key))
            && intent.core != phrase
        {
            // A name stem alone can also be a street or city. Require the
            // requested facility category before using a relaxed prefix hit.
            for (_, entry) in lexicon
                .prefixed(intent.core)
                .filter(|(key, _)| !key.starts_with(phrase))
            {
                name_plan(vec![entry, category], -8, 3, true);
            }
        }
        if let Some(kana) = hiragana_key(phrase)
            && let Some(entry) = lexicon.exact(&kana)
        {
            name_plan(vec![entry], 0, 1, false);
        }
    }

    let best_depth = parsed
        .hypotheses
        .iter()
        .filter(|item| !item.alias)
        .map(|item| item.parents.len())
        .max()
        .unwrap_or(0);
    for item in &parsed.hypotheses {
        let depth = item.parents.len();
        let tier = u8::from(depth < best_depth) + u8::from(item.alias);
        let qualified: Vec<Vec<u32>> = item
            .parents
            .iter()
            .enumerate()
            .map(|(i, part)| {
                let mut terms: Vec<_> = lexicon
                    .exact(&part.key)
                    .map(|term| term.id)
                    .into_iter()
                    .collect();
                for pair in item
                    .parents
                    .windows(2)
                    .enumerate()
                    .filter_map(|(at, pair)| (i == at || i == at + 1).then_some(pair))
                {
                    if let Some(joined) = lexicon.exact(&format!("{}{}", pair[0].key, pair[1].key))
                    {
                        terms.push(joined.id);
                    }
                }
                terms
            })
            .filter(|ids| !ids.is_empty())
            .collect();
        let mut add_address = |entries, bonus, tier| {
            add_plan(
                plans,
                entries,
                Clause {
                    terms: Vec::new(),
                    parents: qualified.clone(),
                    bonus,
                    evidence: Evidence::Address,
                },
                tier,
                truncated,
            );
        };
        if let Some(street) = &item.street {
            if item.street_prefix && item.number.is_none() {
                for (key, entry) in lexicon.prefixed(&street.key) {
                    if street_key_matches(item, key) {
                        add_address(vec![entry], 40, tier);
                    }
                }
            } else if let Some(entry) = lexicon.exact(&street.key) {
                if let Some(number) = &item.number {
                    for key in [&number.index_key, &number.part.key]
                        .into_iter()
                        .collect::<BTreeSet<_>>()
                    {
                        if let Some(number) = lexicon.exact(key) {
                            add_address(vec![entry, number], 75 - i64::from(item.alias) * 2, tier);
                        }
                    }
                } else {
                    add_address(vec![entry], 42 - i64::from(item.alias) * 2, tier);
                }
            }
        } else if let Some((last, parents)) = item.parents.split_last() {
            if let Some(entry) = lexicon.exact(&last.key) {
                add_address(vec![entry], 45, 0);
            }
            if let Some(parent) = parents.last()
                && let Some(entry) = lexicon.exact(&format!("{}{}", parent.key, last.key))
            {
                add_address(vec![entry], 50, 0);
            }
        }
    }
}

struct PlaceIntent<'a> {
    core: &'a str,
    authority: Option<&'static str>,
    category: Option<&'static [&'static str]>,
}

impl<'a> PlaceIntent<'a> {
    fn new(phrase: &'a str, has_focus: bool) -> Self {
        let category: Option<&[&str]> = if has_focus {
            match phrase {
                "コンビニ" | "コンビニエンスストア" | "convenience store" | "convenience_store" => {
                    Some(&["convenience_store"])
                }
                "病院" | "hospital" => Some(&["hospital"]),
                "ホテル" | "hotel" => Some(&["hotel"]),
                "薬局" | "pharmacy" => Some(&["pharmacy", "pharmacy_and_drug_store"]),
                "郵便局" | "post office" | "post_office" => Some(&["post_office"]),
                "カフェ" | "cafe" | "coffee_shop" => Some(&["cafe", "coffee_shop"]),
                "駅" | "station" | "train_station" => Some(&["train_station"]),
                _ => None,
            }
        } else {
            None
        };
        let mut authority = None;
        let mut core = phrase;
        for (suffix, key) in [
            ("空港", "airport"),
            ("駅", "train_station"),
            ("ドーム", "stadium"),
            ("競技場", "stadium"),
            ("庁舎", "government_office"),
            ("庁", "government_office"),
            ("病院", "hospital"),
            ("大学", "college_university"),
        ] {
            if let Some(stem) = phrase
                .strip_suffix(suffix)
                .filter(|stem| stem.chars().count() >= 2)
            {
                authority = Some(key);
                // "東京" alone is not name evidence for a venue named "東京ドーム".
                if !matches!(suffix, "ドーム" | "競技場") {
                    core = stem;
                }
                break;
            }
        }
        Self {
            core,
            authority,
            category,
        }
    }

    fn category_keys(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.category
            .into_iter()
            .flatten()
            .copied()
            .chain(self.authority)
    }
}

struct Candidate {
    point: [f64; 2],
    address_score: Option<i64>,
    name_score: Option<i64>,
    same_core: bool,
    authority: bool,
    spatial: f64,
}

impl Candidate {
    fn new(point: [f64; 2]) -> Self {
        Self {
            point,
            address_score: None,
            name_score: None,
            same_core: false,
            authority: false,
            spatial: 0.0,
        }
    }

    fn record(&mut self, clause: &Clause, posting: &Posting) {
        let score = i64::from(posting.score)
            + clause.bonus
            + 4 * clause
                .parents
                .iter()
                .filter(|ids| ids.iter().any(|id| posting.terms.binary_search(id).is_ok()))
                .count() as i64;
        match clause.evidence {
            Evidence::Address => self.address_score = self.address_score.max(Some(score)),
            Evidence::Name { core, authority } => {
                self.name_score = self.name_score.max(Some(score));
                self.same_core |= core && posting.score >= 10;
                self.authority |=
                    authority.is_some_and(|id| posting.terms.binary_search(&id).is_ok());
            }
        }
    }

    fn score(&self, focus: Option<[f64; 2]>) -> f64 {
        self.address_score.max(self.name_score).unwrap_or_default() as f64
            + self.spatial
            + focus.map_or(0.0, |center| position_bonus(center, self.point))
    }
}

fn rank_candidates(
    candidates: BTreeMap<BlockRef, Candidate>,
    focus: Option<[f64; 2]>,
    intent: &PlaceIntent<'_>,
    document_limit: usize,
) -> (Vec<(BlockRef, f64, Candidate)>, bool) {
    let mut ranked: Vec<_> = candidates.into_iter().collect();
    ranked.sort_unstable_by(|(a_ref, a), (b_ref, b)| {
        b.score(focus)
            .total_cmp(&a.score(focus))
            .then_with(|| a_ref.cmp(b_ref))
    });

    // Keep a diverse set of vote centers. A close neighbor is the same vote even
    // on opposite sides of a grid boundary. Distances are never chained.
    let mut centers = Vec::new();
    let mut votes = Vec::new();
    for (_, candidate) in &ranked {
        if candidate.same_core
            && candidate.address_score.is_none()
            && !centers
                .iter()
                .any(|&point| haversine_km(point, candidate.point) < 0.1)
        {
            centers.push(candidate.point);
            if centers.len() == STAGE_ONE_LIMIT {
                break;
            }
        }
    }
    for (_, candidate) in &mut ranked {
        if candidate.same_core && candidate.address_score.is_none() {
            candidate.spatial = spatial_consensus(candidate.point, &centers, focus.is_some());
            if intent.authority.is_some() && candidate.authority {
                candidate.spatial += 7.0;
            }
        }
    }
    ranked.sort_unstable_by(|(a_ref, a), (b_ref, b)| {
        b.score(focus)
            .total_cmp(&a.score(focus))
            .then_with(|| a_ref.cmp(b_ref))
    });

    let omitted_candidates = ranked.len() > document_limit;
    // Reserve the first pass for distinct sites. Fill any remaining slots with
    // duplicates, whose documents can still distinguish a venue from its tenants.
    let mut ranked_sites = Vec::new();
    let mut ranked_duplicates = Vec::new();
    for (block, candidate) in ranked {
        let score = candidate.score(focus);
        let duplicate = candidate.address_score.is_none()
            && ranked_sites
                .iter()
                .any(|&point| haversine_km(point, candidate.point) < 0.1);
        if duplicate {
            ranked_duplicates.push((block, score, candidate));
        } else {
            ranked_sites.push(candidate.point);
            votes.push((block, score, candidate));
            if votes.len() == STAGE_ONE_LIMIT {
                break;
            }
        }
    }
    let mut ranked: Vec<_> = votes
        .into_iter()
        .chain(ranked_duplicates)
        .take(STAGE_ONE_LIMIT)
        .collect();
    if intent.authority.is_some() {
        // Keep several distinct sites in the document budget, and allow another
        // strong name candidate at the same site to establish which is the venue.
        let diverse_count = document_limit.div_ceil(2).min(ranked.len());
        ranked[diverse_count..]
            .sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    }
    (ranked, omitted_candidates)
}

fn street_key_matches(item: &AddressHypothesis, actual: &str) -> bool {
    let Some(street) = &item.street else {
        return false;
    };
    if actual == street.key {
        return true;
    }
    item.street_prefix
        && actual
            .strip_prefix(&street.key)
            .and_then(|tail| tail.strip_suffix("丁目"))
            .is_some_and(|digits| {
                normalize_address_number(digits).is_some_and(|key| !key.contains('-'))
            })
}

fn address_street_label(raw: &serde_json::Value) -> String {
    raw["address_levels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|level| level["value"].as_str())
        .chain(raw["street"].as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn point_source(summary: &Summary) -> PointSource {
    match summary.entity.representative_method {
        Some(RepresentativeMethod::DivisionLandSurface) => return PointSource::DivisionLandSurface,
        Some(RepresentativeMethod::StreetRepresentative) => {
            return PointSource::StreetRepresentative;
        }
        _ => {}
    }
    match summary.kind.as_str() {
        "division" => PointSource::DivisionPoint,
        "address" => PointSource::AddressPoint,
        _ => PointSource::PlacePoint,
    }
}

fn division_level(name: &str) -> MatchLevel {
    if name.ends_with("丁目") {
        MatchLevel::Chome
    } else if matches!(name, "北海道" | "東京都") || name.ends_with(['府', '県']) {
        MatchLevel::Prefecture
    } else if name.ends_with('郡') {
        MatchLevel::County
    } else if name.ends_with('区') {
        MatchLevel::Ward
    } else if name.ends_with(['市', '町', '村']) {
        MatchLevel::Municipality
    } else {
        MatchLevel::Town
    }
}

fn ordered_parents(parents: &[AddressPart], actual: impl IntoIterator<Item = String>) -> bool {
    let mut remaining = parents;
    for actual in actual {
        let matches_joined = |actual: &str| {
            let mut joined = String::new();
            remaining.iter().enumerate().find_map(|(i, part)| {
                joined.push_str(&part.key);
                (actual == joined).then_some(i + 1)
            })
        };
        let count = matches_joined(&actual).or_else(|| {
            let (_, municipality) = actual.split_once('郡')?;
            if municipality.ends_with(['町', '村']) {
                matches_joined(municipality)
            } else {
                None
            }
        });
        if let Some(count) = count {
            remaining = &remaining[count..];
        }
        if remaining.is_empty() {
            return true;
        }
    }
    remaining.is_empty()
}

fn verify_address(
    document: &Document,
    query: &AddressQuery,
    text: &str,
    notation: PlaceNotation,
) -> Option<(MatchInfo, f64)> {
    let compact_key = |text: &str| notation.compact(text);
    let summary = &document.summary;
    let name = compact_key(&summary.name);
    let raw = document.raw_address.as_ref();
    let mut best: Option<(MatchInfo, f64)> = None;
    for item in &query.hypotheses {
        let (level, point_source, priority) =
            match (summary.kind.as_str(), &item.street, &item.number) {
                ("division", None, None) => {
                    let (last, parents) = item.parents.split_last()?;
                    if !ordered_parents(
                        parents,
                        document.admin_hierarchy.iter().map(|s| compact_key(s)),
                    ) || name != last.key
                    {
                        continue;
                    }
                    (division_level(&name), PointSource::DivisionPoint, 85.0)
                }
                ("division", Some(_), None) => {
                    if !street_key_matches(item, &name)
                        || !ordered_parents(
                            &item.parents,
                            document.admin_hierarchy.iter().map(|s| compact_key(s)),
                        )
                    {
                        continue;
                    }
                    let level = if name.ends_with("丁目") {
                        MatchLevel::Chome
                    } else {
                        MatchLevel::Town
                    };
                    (level, PointSource::DivisionPoint, 90.0)
                }
                ("address", Some(_), number) => {
                    let Some(raw) = raw else { continue };
                    let Some(street) = raw["street"].as_str().map(compact_key) else {
                        continue;
                    };
                    if raw["country"] != "JP"
                        || !street_key_matches(item, &street)
                        || !ordered_parents(
                            &item.parents,
                            raw["address_levels"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|level| level["value"].as_str())
                                .map(compact_key),
                        )
                    {
                        continue;
                    }
                    if let Some(number) = number {
                        let Some(actual) = raw["number"].as_str().map(compact_key) else {
                            continue;
                        };
                        let exact = actual == number.part.key;
                        if !exact
                            && normalize_address_number(&actual).as_deref()
                                != Some(&number.index_key)
                        {
                            continue;
                        }
                        if item.street_prefix {
                            (MatchLevel::Town, PointSource::SampledStreetPoint, 60.0)
                        } else {
                            (
                                MatchLevel::Block,
                                PointSource::AddressPoint,
                                100.0 + if exact { 4.0 } else { 0.0 },
                            )
                        }
                    } else {
                        let level = if item.street_prefix {
                            MatchLevel::Town
                        } else if street.ends_with("丁目") {
                            MatchLevel::Chome
                        } else {
                            MatchLevel::Town
                        };
                        (level, PointSource::SampledStreetPoint, 65.0)
                    }
                }
                _ => continue,
            };
        let tail = text[item.unmatched_tail.clone()].trim_start();
        let postcode_status = match (
            &query.postcode,
            raw.and_then(|raw| raw["postcode"].as_str())
                .filter(|s| !s.trim().is_empty()),
        ) {
            (None, _) => PostcodeStatus::Absent,
            (Some(_), None) => PostcodeStatus::Unverified,
            (Some(postcode), Some(actual)) => {
                let digits: String = normalize(actual)
                    .chars()
                    .filter(char::is_ascii_digit)
                    .collect();
                if digits == postcode.key {
                    PostcodeStatus::Verified
                } else {
                    PostcodeStatus::Conflict
                }
            }
        };
        let relation = if !tail.is_empty() || postcode_status == PostcodeStatus::Conflict {
            MatchRelation::Parent
        } else if item.street_prefix {
            MatchRelation::Prefix
        } else {
            MatchRelation::Exact
        };
        let score = priority + item.parents.len() as f64
            - if item.alias { 3.0 } else { 0.0 }
            - if relation == MatchRelation::Parent {
                22.0
            } else {
                0.0
            }
            + if postcode_status == PostcodeStatus::Verified {
                4.0
            } else {
                0.0
            };
        let info = MatchInfo {
            level,
            relation,
            unmatched_tail: tail.to_owned(),
            point_source,
            postcode_status,
        };
        if best.as_ref().is_none_or(|(_, current)| score > *current) {
            best = Some((info, score));
        }
    }
    best
}

fn name_match(
    doc: &Document,
    phrase: &str,
    intent: &PlaceIntent<'_>,
    candidate: &Candidate,
    forward: bool,
) -> Option<MatchInfo> {
    let summary = &doc.summary;
    if !forward {
        return Some(MatchInfo::suggestion(summary));
    }
    if summary.kind == "address" {
        return None;
    }
    let name = normalize(&summary.name);
    let display_core = name.split(['(', '（']).next().unwrap_or(&name).trim();
    let display_core = display_core.strip_prefix("jr ").unwrap_or(display_core);
    let level = if summary.kind == "division" {
        division_level(&name)
    } else if intent.category.is_some() {
        MatchLevel::Category
    } else {
        MatchLevel::Poi
    };
    let venue_alias = candidate.authority
        && display_core.strip_suffix(phrase).is_some_and(|modifier| {
            ![
                "入口",
                "出口",
                "ホーム",
                "番線",
                "窓口",
                "売場",
                "売店",
                "改札",
                "支店",
                "出張所",
            ]
            .iter()
            .any(|part| modifier.contains(part))
        });
    let relation = if display_core == phrase || level == MatchLevel::Category || venue_alias {
        MatchRelation::Exact
    } else if name.starts_with(phrase) && intent.authority.is_none() {
        MatchRelation::Prefix
    } else {
        MatchRelation::Related
    };
    Some(MatchInfo {
        level,
        relation,
        unmatched_tail: String::new(),
        point_source: point_source(summary),
        postcode_status: PostcodeStatus::Absent,
    })
}

fn rank_venue_hits(hits: &mut [Hit]) {
    let venues: Vec<_> = hits
        .iter()
        .filter(|hit| {
            hit.match_info.as_ref().is_some_and(|info| {
                info.level == MatchLevel::Poi && info.relation == MatchRelation::Exact
            })
        })
        .map(|hit| (hit.summary.point, hit.score))
        .collect();
    for hit in hits.iter_mut().filter(|hit| {
        hit.match_info.as_ref().is_some_and(|info| {
            info.level == MatchLevel::Poi && info.relation == MatchRelation::Related
        })
    }) {
        if let Some(score) = venues
            .iter()
            .filter(|(point, _)| haversine_km(*point, hit.summary.point) < 0.5)
            .map(|(_, score)| *score)
            .max_by(f64::total_cmp)
        {
            hit.score = hit.score.min(score - 0.01);
        }
    }
    order_hits(hits);
}

fn order_hits(hits: &mut [Hit]) {
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.summary.id.cmp(&b.summary.id))
            .then_with(|| a.summary.kind.cmp(&b.summary.kind))
    });
}

fn haversine_km([lon, lat]: [f64; 2], [other_lon, other_lat]: [f64; 2]) -> f64 {
    let a = ((lat - other_lat).to_radians() / 2.0).sin().powi(2)
        + lat.to_radians().cos()
            * other_lat.to_radians().cos()
            * ((lon - other_lon).to_radians() / 2.0).sin().powi(2);
    12_742.0 * a.clamp(0.0, 1.0).sqrt().asin()
}

fn position_bonus(center: [f64; 2], point: [f64; 2]) -> f64 {
    12.0 / (1.0 + haversine_km(center, point))
}

fn spatial_consensus(point: [f64; 2], centers: &[[f64; 2]], focused: bool) -> f64 {
    let mut support = 0.0;
    let mut independent = 0;
    for &center in centers {
        let distance = haversine_km(point, center);
        if (0.1..2.5).contains(&distance) {
            independent += 1;
            support += 1.0 - distance / 2.5;
        }
    }
    if !focused && independent >= 2 {
        8.0 + 2.0 * support
    } else {
        2.0 * support.min(1.0)
    }
}

fn query_place_stem(normalized_query: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        "空港",
        "公園",
        "大学",
        "タワー",
        "病院",
        "駅",
        "城",
        "市",
        "区",
        "町",
        "村",
        "港",
    ];
    for suffix in SUFFIXES {
        if let Some(stem) = normalized_query.strip_suffix(suffix) {
            if stem.chars().count() >= 2 {
                return stem;
            }
        }
    }
    normalized_query
}

fn matches_qualified_division(doc: &Document, compact_name: &str, compact_query: &str) -> bool {
    let Some(mut remaining) = compact_query
        .strip_suffix(compact_name)
        .filter(|prefix| !prefix.is_empty())
    else {
        return false;
    };
    for parent in doc.admin_hierarchy.iter().rev() {
        let parent: String = normalize(parent).split_whitespace().collect();
        if let Some(prefix) = remaining.strip_suffix(&parent) {
            if prefix.is_empty() {
                return true;
            }
            remaining = prefix;
        }
    }
    false
}

fn rerank_hits(hits: &mut [Hit], query_text: &str) {
    let q = normalize(query_text);
    if q.is_empty() {
        return;
    }
    let stem = query_place_stem(&q);
    let stem_ok = stem.chars().count() >= 2;
    let compact_query: String = q.split_whitespace().collect();

    for hit in hits.iter_mut() {
        let name = normalize(&hit.summary.name);
        let mut bonus = 0.0;

        let qualified_division = hit.summary.kind == "division"
            && hit.document.as_ref().is_some_and(|doc| {
                let compact_name: String = name.split_whitespace().collect();
                matches_qualified_division(doc, &compact_name, &compact_query)
            });
        if name == q || qualified_division {
            bonus += 8.0;
            if hit.summary.kind == "division" {
                bonus += 4.0;
            }
        } else if name.starts_with(&q) {
            let extra = name.chars().count().saturating_sub(q.chars().count()) as f64;
            bonus += (3.0 - extra * 0.1).max(0.5);
        }

        if let Some(doc) = &hit.document {
            if stem_ok && !doc.admin_hierarchy.is_empty() {
                let matches_local = doc
                    .admin_hierarchy
                    .iter()
                    .skip(2)
                    .any(|part| normalize(part).contains(stem));
                let matches_pref = doc
                    .admin_hierarchy
                    .get(1)
                    .is_some_and(|part| normalize(part).contains(stem));
                if matches_local {
                    bonus += 4.5;
                } else if matches_pref {
                    bonus += 1.5;
                }
            }

            if let Some(conf) = doc.confidence {
                bonus += conf.clamp(0.0, 1.0) * 3.0;
            }
            if let Some(raw_addr) = &doc.raw_address {
                if let Some(arr) = raw_addr.as_array() {
                    let has_postcode = arr.iter().any(|a| {
                        a.get("postcode")
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.trim().is_empty())
                    });
                    let has_freeform = arr.iter().any(|a| {
                        a.get("freeform")
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.trim().is_empty())
                    });
                    if has_postcode {
                        bonus += 1.5;
                    }
                    if has_freeform {
                        bonus += 1.0;
                    }
                }
            }
        }

        hit.score += bonus;
    }

    order_hits(hits);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rerank_promotes_real_station_over_misplaced_outliers_and_partial_shops() {
        let mut hits = vec![
            Hit {
                summary: Summary {
                    id: "eniwa".into(),
                    name: "札幌駅".into(),
                    kind: "place".into(),
                    point: [141.5866, 42.8829],
                    operating_status: None,
                    entity: Default::default(),
                },
                score: 20.0,
                match_info: None,
                document: Some(Document {
                    summary: Summary {
                        id: "eniwa".into(),
                        name: "札幌駅".into(),
                        kind: "place".into(),
                        point: [141.5866, 42.8829],
                        operating_status: None,
                        entity: Default::default(),
                    },
                    source_release: "2026-11-18.0".into(),
                    confidence: Some(0.88),
                    raw_address: Some(
                        json!([{"locality": "恵庭市", "postcode": null, "freeform": null}]),
                    ),
                    admin_hierarchy: vec![
                        "日本".into(),
                        "北海道".into(),
                        "Eniwa".into(),
                        "恵庭市".into(),
                    ],
                    precision: "point".into(),
                    duplicate_group: None,
                    details: Default::default(),
                }),
            },
            Hit {
                summary: Summary {
                    id: "shop".into(),
                    name: "ネオンズ 札幌駅 Jr55ビル店".into(),
                    kind: "place".into(),
                    point: [141.3477, 43.0674],
                    operating_status: None,
                    entity: Default::default(),
                },
                score: 20.0,
                match_info: None,
                document: Some(Document {
                    summary: Summary {
                        id: "shop".into(),
                        name: "ネオンズ 札幌駅 Jr55ビル店".into(),
                        kind: "place".into(),
                        point: [141.3477, 43.0674],
                        operating_status: None,
                        entity: Default::default(),
                    },
                    source_release: "2026-11-18.0".into(),
                    confidence: Some(0.96),
                    raw_address: Some(
                        json!([{"locality": "札幌市中央区", "postcode": "060-0005", "freeform": "北5条西5"}]),
                    ),
                    admin_hierarchy: vec![
                        "日本".into(),
                        "北海道".into(),
                        "Sapporo".into(),
                        "札幌市".into(),
                    ],
                    precision: "point".into(),
                    duplicate_group: None,
                    details: Default::default(),
                }),
            },
            Hit {
                summary: Summary {
                    id: "real".into(),
                    name: "札幌駅".into(),
                    kind: "place".into(),
                    point: [141.3508, 43.0686],
                    operating_status: None,
                    entity: Default::default(),
                },
                score: 20.0,
                match_info: None,
                document: Some(Document {
                    summary: Summary {
                        id: "real".into(),
                        name: "札幌駅".into(),
                        kind: "place".into(),
                        point: [141.3508, 43.0686],
                        operating_status: None,
                        entity: Default::default(),
                    },
                    source_release: "2026-11-18.0".into(),
                    confidence: Some(0.96),
                    raw_address: Some(
                        json!([{"locality": "札幌市中央区", "postcode": "060-0806", "freeform": "北海道"}]),
                    ),
                    admin_hierarchy: vec![
                        "日本".into(),
                        "北海道".into(),
                        "Sapporo".into(),
                        "札幌市".into(),
                        "北区".into(),
                    ],
                    precision: "point".into(),
                    duplicate_group: None,
                    details: Default::default(),
                }),
            },
        ];

        rerank_hits(&mut hits, "札幌駅");
        assert_eq!(hits[0].summary.id, "real");
    }

    #[test]
    fn cluster_bonus_prefers_dense_station_cluster_over_isolated_outliers() {
        let mk = |offset: u64, pt: [f64; 2]| {
            (
                BlockRef {
                    offset,
                    compressed: 10,
                    expanded: 10,
                },
                20_i64,
                pt,
            )
        };
        let candidates = vec![
            mk(1, [141.5866, 42.8829]), // isolated Eniwa outlier
            mk(2, [141.5633, 42.9786]), // isolated Kitahiroshima outlier
            mk(3, [141.3508, 43.0686]), // Sapporo Station
            mk(4, [141.3477, 43.0674]), // nearby shop 1
            mk(5, [141.3542, 43.0693]), // nearby shop 2
            mk(6, [141.3506, 43.0717]), // nearby shop 3
        ];
        let candidates = candidates
            .into_iter()
            .map(|(block, score, point)| {
                let candidate = Candidate {
                    same_core: true,
                    name_score: Some(score),
                    ..Candidate::new(point)
                };
                (block, candidate)
            })
            .collect();
        let (ranked, _) = rank_candidates(
            candidates,
            None,
            &PlaceIntent::new("札幌駅", false),
            SEARCH_LIMIT,
        );
        assert_eq!(ranked[0].0.offset, 3);
        for (block, _, candidate) in ranked {
            if block.offset <= 2 {
                assert_eq!(candidate.spatial, 0.0);
            }
        }
    }
}

use crate::lexicon::reading_key_with_notation;
use crate::{
    AdminPosting, GramPosting, NamePosting, PAGE_LIMIT, SpatialPage, StreetPosting, TreeRoot,
    bigrams, key, name_rank, valid_key,
};
use serde_json::Value;
use std::{cmp::Reverse, collections::BinaryHeap};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum ReadTree {
    AddressNumber,
    AddressStreet,
    Name,
    Admin,
    AdminParent,
    GramCount,
    Gram,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct TreeRead {
    kind: ReadTree,
    priority: usize,
    section: usize,
    prefix: String,
    height: u8,
    block: BlockRef,
}

impl TreeRead {
    fn new(kind: ReadTree, section: usize, prefix: String, tree: TreeRoot) -> Self {
        Self {
            kind,
            priority: 0,
            section,
            prefix,
            height: tree.height,
            block: tree.root,
        }
    }
}

fn child_tasks(task: &TreeRead, directory: &ChunkDirectory) -> Vec<TreeRead> {
    let blocks: Vec<_> = if task.kind == ReadTree::GramCount {
        directory.block_for(&task.prefix).into_iter().collect()
    } else {
        directory.blocks_for_prefix(&task.prefix).collect()
    };
    blocks
        .into_iter()
        .map(|block| TreeRead {
            height: task.height - 1,
            block,
            ..task.clone()
        })
        .collect()
}

enum TreePage {
    Directory(ChunkDirectory),
    Leaf(Vec<(String, Value)>),
}

#[derive(Clone, Copy)]
enum V3Match {
    Name {
        relation: MatchRelation,
        level: MatchLevel,
    },
    Admin,
    AdminParent {
        end: usize,
    },
    Street,
    Number,
}

#[derive(Clone, Copy)]
struct RankedV3 {
    score: i32,
    matched: V3Match,
    unclassified: bool,
}

fn select_v3_documents(
    mut ranked: Vec<(BlockRef, RankedV3)>,
    cap: usize,
) -> Vec<(BlockRef, RankedV3)> {
    if ranked.len() <= cap {
        return ranked;
    }
    if cap < SEARCH_LIMIT {
        ranked.truncate(cap);
        return ranked;
    }
    // Only documents have coordinates. Keep divisions and related names that
    // can locate the venue when the exact names are outliers.
    let mut selected: Vec<_> = ranked.drain(..cap / 2).collect();
    if !selected.iter().any(|(_, candidate)| candidate.unclassified)
        && let Some(index) = ranked
            .iter()
            .position(|(_, candidate)| candidate.unclassified)
    {
        selected.push(ranked.remove(index));
    }
    let mut related = selected
        .iter()
        .filter(|(_, candidate)| candidate.is_related())
        .count();
    while related < 4 {
        let Some(index) = ranked
            .iter()
            .position(|(_, candidate)| candidate.is_related())
        else {
            break;
        };
        selected.push(ranked.remove(index));
        related += 1;
    }
    selected.extend(ranked.into_iter().take(cap - selected.len()));
    selected
}

impl RankedV3 {
    fn is_related(&self) -> bool {
        matches!(
            self.matched,
            V3Match::Name {
                relation: MatchRelation::Prefix | MatchRelation::Related,
                level: MatchLevel::Poi
            }
        )
    }
}

fn rerank_v3_hits(
    hits: &mut [Hit],
    text: &str,
    intent: &PlaceIntent<'_>,
    focus: Option<[f64; 2]>,
    notation: PlaceNotation,
) {
    let reading_key = |text: &str| reading_key_with_notation(text, notation);
    rerank_hits(hits, text);
    let query = reading_key(text);
    let mut centers = Vec::new();
    let mut related_centers = Vec::new();
    for hit in hits.iter().filter(|hit| hit.summary.kind == "place") {
        let point = hit.summary.point;
        add_vote_center(&mut centers, point);
        if reading_key(&hit.summary.name) != query {
            add_vote_center(&mut related_centers, point);
        }
    }
    for hit in hits.iter_mut() {
        let point = hit.summary.point;
        if let Some(focus) = focus {
            hit.score += position_bonus(focus, point) * 4.0;
        }
        if hit.summary.kind != "address" {
            hit.score += 2.0 * spatial_consensus(point, &centers, focus.is_some());
            if focus.is_none() {
                // Distinct related names corroborate a venue's location even when
                // several mislabeled pins share the queried name.
                hit.score += spatial_consensus(point, &related_centers, false);
            }
            let name = reading_key(&hit.summary.name);
            if hit.summary.kind == "division" && name == query && intent.authority.is_none() {
                hit.score += match hit.summary.entity.subtype.as_deref() {
                    Some("region") => 18.0,
                    Some("county" | "locality") => 12.0,
                    Some("macrohood") => 6.0,
                    _ => 2.0,
                };
            }
            if let Some(authority) = intent.authority {
                if hit.summary.entity.category.as_deref() == Some(authority) {
                    hit.score += 7.0;
                    if name.strip_prefix(&query).is_some_and(|suffix| {
                        let suffix = suffix.trim();
                        suffix.starts_with('(') && suffix.ends_with(')')
                    }) {
                        hit.score += 14.0;
                    }
                } else if hit
                    .document
                    .as_ref()
                    .is_some_and(|doc| doc.details.categories.contains_key(authority))
                {
                    hit.score += 4.0;
                }
            }
            if let Some(doc) = &hit.document {
                if name.contains(intent.core)
                    && doc
                        .admin_hierarchy
                        .iter()
                        .any(|parent| reading_key(parent).contains(intent.core))
                {
                    hit.score += 5.0;
                }
            }
        }
    }
    order_hits(hits);
}

fn add_vote_center(centers: &mut Vec<[f64; 2]>, point: [f64; 2]) {
    if !centers
        .iter()
        .any(|&other| haversine_km(other, point) < 0.1)
    {
        centers.push(point);
    }
}

fn address_street_prefix(item: &AddressHypothesis) -> Option<String> {
    let street = item.street.as_ref()?;
    let parent: String = item.parents.iter().map(|part| part.key.as_str()).collect();
    let place = key(["alias", &parent, &street.key]);
    Some(if item.street_prefix {
        format!("1/{place}")
    } else {
        format!("1/{place}/")
    })
}

fn admin_target(item: &AddressHypothesis) -> Option<(&AddressPart, &[AddressPart])> {
    if item.number.is_some() || item.street_prefix || !item.unmatched_tail.is_empty() {
        return None;
    }
    match &item.street {
        Some(street) => Some((street, &item.parents)),
        None => item.parents.split_last(),
    }
}

fn admin_match_end<'a>(
    posting_key: &str,
    name: &str,
    targets: impl IntoIterator<Item = (&'a str, &'a [AddressPart], usize)>,
    notation: PlaceNotation,
) -> io::Result<Option<usize>> {
    let hierarchy = posting_key
        .split('/')
        .nth(2)
        .ok_or_else(|| crate::invalid("missing OGX administrative hierarchy"))?;
    let hierarchy = crate::decode_key_segment(hierarchy)?;
    let name = notation.compact(name);
    Ok(targets
        .into_iter()
        .filter(|(target, parents, _)| {
            *target == name
                && ordered_parents(
                    parents,
                    hierarchy.split('/').map(|part| notation.compact(part)),
                )
        })
        .map(|(_, _, end)| end)
        .max())
}

#[derive(PartialEq, Eq)]
struct DivisionTarget<'a> {
    name: String,
    parents: &'a [AddressPart],
    end: usize,
}

struct DivisionLookup<'a> {
    priority: usize,
    targets: Vec<DivisionTarget<'a>>,
}

fn division_parent_targets<'a>(
    parsed: &'a AddressQuery,
    text: &str,
    notation: PlaceNotation,
) -> BTreeMap<String, DivisionLookup<'a>> {
    let mut lookups = BTreeMap::<_, DivisionLookup<'a>>::new();
    let mut add = |name: String, parents: &'a [AddressPart], end, priority, qualifier: &str| {
        if text[end..].trim_start().is_empty() {
            return;
        }
        let reading = reading_key_with_notation(&format!("{qualifier}{name}"), notation);
        let lookup = lookups
            .entry(format!("1/{}/", key([reading.as_str()])))
            .or_insert_with(|| DivisionLookup {
                priority,
                targets: Vec::new(),
            });
        lookup.priority = lookup.priority.min(priority);
        let target = DivisionTarget { name, parents, end };
        if !lookup.targets.contains(&target) {
            lookup.targets.push(target);
        }
    };
    for parts in &parsed.administrative {
        for (i, part) in parts.iter().enumerate() {
            if division_level(&part.key) != MatchLevel::Prefecture {
                add(part.key.clone(), &parts[..i], part.span.end, 0, "");
            }
        }
    }
    let mut qualified_starts = Vec::new();
    for item in &parsed.hypotheses {
        let Some(parent) = item
            .parents
            .last()
            .filter(|part| division_level(&part.key) != MatchLevel::Prefecture)
        else {
            continue;
        };
        if let Some(street) = &item.street {
            add(street.key.clone(), &item.parents, street.span.end, 1, "");
            let start = street.span.start;
            let path = (item.parents.as_slice(), start);
            if item.alias || qualified_starts.contains(&path) {
                continue;
            }
            // A division name can end inside an unparsed street or lot suffix.
            // Its qualified alias keeps these lookups local to the municipality.
            qualified_starts.push(path);
            for (at, ch) in text[start..].char_indices() {
                if !ch.is_whitespace() {
                    let end = start + at + ch.len_utf8();
                    add(
                        notation.compact(&text[start..end]),
                        &item.parents,
                        end,
                        2,
                        &parent.key,
                    );
                }
            }
        }
    }
    lookups
}

impl<S: BlockStore> GeoIndex<S> {
    fn collect_v3(
        &self,
        text: &str,
        focus: Option<[f64; 2]>,
        complete: bool,
    ) -> io::Result<SearchResult> {
        let notation = self.notation;
        let reading_key = |text: &str| reading_key_with_notation(text, notation);
        let query = reading_key(text);
        if query.is_empty() {
            return Ok(SearchResult::default());
        }
        let is_category = self
            .sections
            .iter()
            .filter_map(|s| s.v3.as_ref())
            .any(|roots| roots.label_slugs.contains_key(&query));
        if let Some(focus) = focus.filter(|_| is_category) {
            return self.nearest_category(&query, focus);
        }

        let mut parsed = parse_address_with_notation(text, &TownDictionary::default(), notation);
        let normalized = normalize(text);
        let mut intent = PlaceIntent::new(&query, focus.is_some());
        if intent.authority.is_none() {
            for (suffix, authority) in [
                ("役所", "town_hall"),
                (" station", "train_station"),
                (" airport", "airport"),
                (" university", "college_university"),
                (" hospital", "hospital"),
            ] {
                if let Some(core) = query
                    .strip_suffix(suffix)
                    .filter(|s| s.chars().count() >= 2)
                {
                    intent.core = core;
                    intent.authority = Some(authority);
                    break;
                }
            }
        }
        let unqualified = normalized
            .split_once("丁目")
            .filter(|(street, _)| !street.is_empty())
            .map(|(street, _)| format!("{street}丁目"))
            .or_else(|| {
                (normalized.ends_with('町')
                    && !normalized.contains(' ')
                    && !parsed.hypotheses.iter().any(|item| item.street.is_some()))
                .then(|| normalized.clone())
            });
        if !complete
            && (normalized.contains("丁目") || parsed.hypotheses.is_empty())
            && let Some(town) = unqualified
        {
            // Use the supplied street boundary as a hypothesis. The indexed
            // canonical street and any supplied number still have to match.
            let dictionary = TownDictionary::new(vec![geo_text_norm::Town {
                id: String::new(),
                name: town,
                municipality: Vec::new(),
            }]);
            for item in parse_address_with_notation(text, &dictionary, notation).hypotheses {
                if !parsed.hypotheses.contains(&item) {
                    parsed.hypotheses.push(item);
                }
            }
        }
        let numbered = !complete && parsed.hypotheses.iter().any(|item| item.number.is_some());
        let structured = !complete && (numbered || intent.authority.is_none());
        let cap = if numbered { 4 } else { SEARCH_LIMIT };
        let mut truncated = false;
        let mut address_truncated = false;
        let mut matched_street = false;
        let mut name_truncated = false;
        let mut pending = BTreeSet::new();
        let mut counts = BTreeMap::<(usize, String), u64>::new();
        let mut grams = if !complete && !is_category && !numbered {
            bigrams(&query)
        } else {
            Vec::new()
        };
        let mut street_hypotheses: Vec<_> = parsed
            .hypotheses
            .iter()
            .filter(|item| {
                !item.alias
                    || item.street.as_ref().is_some_and(|street| {
                        // The index already includes aliases with leading 大字/字 removed.
                        !street.key.starts_with("大字") && !street.key.starts_with('字')
                    })
            })
            .filter_map(|item| Some((address_street_prefix(item)?, item)))
            .collect();
        street_hypotheses
            .sort_by_key(|(_, item)| (item.alias, item.street_prefix, Reverse(item.parents.len())));
        let admin_targets: BTreeSet<_> = parsed
            .hypotheses
            .iter()
            .filter_map(admin_target)
            .filter(|(_, parents)| !parents.is_empty())
            .map(|(target, _)| format!("1/{}/", key([reading_key(&target.key).as_str()])))
            .collect();
        let structured_lookup =
            structured && (!street_hypotheses.is_empty() || !admin_targets.is_empty());
        let mut budget = self.v3_budget(if structured_lookup { 4 } else { cap });
        for (section, index) in self.sections.iter().enumerate() {
            let roots = index.v3.as_ref().expect("manifest version validated");
            if !numbered {
                let alias = if is_category {
                    format!("{}/", key([query.as_str()]))
                } else {
                    key([query.as_str()])
                };
                pending.insert(TreeRead::new(
                    ReadTree::Name,
                    section,
                    format!("1/{alias}"),
                    roots.names,
                ));
            }
            if let Some(slugs) = roots.label_slugs.get(&query) {
                for slug in slugs {
                    pending.insert(TreeRead::new(
                        ReadTree::Name,
                        section,
                        format!("1/{}/", key([slug.as_str()])),
                        roots.names,
                    ));
                }
            }
            if structured && !numbered {
                for prefix in &admin_targets {
                    pending.insert(TreeRead::new(
                        ReadTree::Admin,
                        section,
                        prefix.clone(),
                        roots.admin,
                    ));
                }
            }
            if structured {
                let mut prefixes = BTreeSet::new();
                for (priority, (prefix, _)) in street_hypotheses.iter().enumerate() {
                    if prefixes.insert(prefix) {
                        let mut task = TreeRead::new(
                            ReadTree::AddressStreet,
                            section,
                            prefix.clone(),
                            roots.address,
                        );
                        task.priority = priority;
                        pending.insert(task);
                    }
                }
            }
        }
        // The manifest copies two top directories so the first child GET can
        // run alongside its root. Check the copy against the physical page.
        let hints: BTreeMap<_, _> = self
            .sections
            .iter()
            .filter_map(|s| s.v3.as_ref())
            .flat_map(|roots| {
                [
                    (roots.address.root, roots.address_directory.as_ref()),
                    (roots.grams.root, roots.grams_directory.as_ref()),
                ]
            })
            .filter_map(|(root, hint)| hint.map(|hint| (root, hint)))
            .collect();
        let mut pages = BTreeMap::new();
        let mut candidates = BTreeMap::new();
        let mut division_targets: Option<BTreeMap<_, DivisionLookup<'_>>> = None;
        for stage in 1..V3_SEARCH_STAGES {
            if pending.is_empty() {
                break;
            }
            let hinted_children: Vec<_> = pending
                .iter()
                .flat_map(|task| {
                    hints
                        .get(&task.block)
                        .into_iter()
                        .flat_map(|dir| child_tasks(task, dir))
                })
                .collect();
            pending.extend(hinted_children);
            let mut requests = Vec::new();
            let mut seen = BTreeSet::new();
            for task in &pending {
                if !pages.contains_key(&task.block) && seen.insert(task.block) {
                    requests.push(task.block);
                }
            }
            budget.prefetch(&self.store, &requests, BlockKind::Index, stage)?;
            for block in requests {
                let Some(rows): Option<Vec<(String, Value)>> =
                    budget.read(&self.store, block, BlockKind::Index, stage)?
                else {
                    truncated = true;
                    continue;
                };
                validate_keys(&rows)?;
                if rows.iter().any(|(key, _)| !valid_key(key)) {
                    return Err(crate::invalid("invalid OGX tree key encoding"));
                }
                let task = pending.iter().find(|task| task.block == block).unwrap();
                let page = if task.height == 0 {
                    validate_leaf(&budget, task, &rows)?;
                    TreePage::Leaf(rows)
                } else {
                    let mut directory = Vec::with_capacity(rows.len());
                    if rows.is_empty() {
                        return Err(crate::invalid("empty OGX tree directory"));
                    }
                    for (key, value) in rows {
                        let child = decode_value(value)?;
                        budget.child(block, child, PAGE_LIMIT)?;
                        if child.offset >= block.offset {
                            return Err(crate::invalid("invalid OGX tree child order"));
                        }
                        directory.push((key, child));
                    }
                    let directory = ChunkDirectory(directory);
                    if hints.get(&block).is_some_and(|hint| **hint != directory) {
                        return Err(crate::invalid("OGX root directory disagrees with manifest"));
                    }
                    TreePage::Directory(directory)
                };
                pages.insert(block, page);
            }
            let mut frontier = std::mem::take(&mut pending);
            let mut processed = BTreeSet::new();
            while let Some(task) = frontier.pop_first() {
                if !processed.insert(task.clone()) {
                    continue;
                }
                match pages.get(&task.block) {
                    Some(TreePage::Directory(directory)) if task.height > 0 => {
                        for child in child_tasks(&task, directory) {
                            if pages.contains_key(&child.block) {
                                frontier.insert(child);
                            } else {
                                pending.insert(child);
                            }
                        }
                    }
                    Some(TreePage::Leaf(rows)) if task.height == 0 => {
                        let mut record = |block, candidate: RankedV3| {
                            candidates
                                .entry(block)
                                .and_modify(|current: &mut RankedV3| {
                                    if candidate.score > current.score
                                        || matches!((candidate.matched, current.matched),
                                            (V3Match::AdminParent { end }, V3Match::AdminParent { end: old }) if end > old)
                                    {
                                        *current = candidate;
                                    }
                                })
                                .or_insert(candidate);
                        };
                        for (key, value) in prefixed_rows(rows, &task.prefix) {
                            match task.kind {
                                ReadTree::Name => {
                                    let NamePosting(
                                        block,
                                        raw,
                                        _,
                                        kind,
                                        category_slug,
                                        support,
                                        priority,
                                    ) = decode_value(value.clone())?;
                                    let alias = reading_key(&raw);
                                    let category = kind == "category";
                                    let exact = alias == query;
                                    let relation = if category || exact {
                                        MatchRelation::Exact
                                    } else if alias.starts_with(&query) {
                                        MatchRelation::Prefix
                                    } else if kind == "boundary" {
                                        MatchRelation::Related
                                    } else {
                                        continue;
                                    };
                                    let authority = intent.authority.is_some()
                                        && category_slug.as_deref() == intent.authority;
                                    let administrative_alias = exact
                                        && matches!(kind.as_str(), "reading_short" | "admin_short");
                                    record(
                                        block,
                                        RankedV3 {
                                            score: 23_000 * i32::from(administrative_alias)
                                                + name_rank(
                                                    exact || category,
                                                    &kind,
                                                    support,
                                                    priority,
                                                )
                                                + if authority { 4_000 } else { 0 },
                                            matched: V3Match::Name {
                                                relation,
                                                level: if category {
                                                    MatchLevel::Category
                                                } else {
                                                    MatchLevel::Poi
                                                },
                                            },
                                            unclassified: category_slug.is_none(),
                                        },
                                    );
                                }
                                ReadTree::Admin => {
                                    let AdminPosting(_, name, _, block) =
                                        decode_value(value.clone())?;
                                    let targets =
                                        parsed.hypotheses.iter().filter_map(admin_target).map(
                                            |(target, parents)| {
                                                (target.key.as_str(), parents, target.span.end)
                                            },
                                        );
                                    if admin_match_end(key, &name, targets, notation)?.is_some() {
                                        record(
                                            block,
                                            RankedV3 {
                                                score: 220_000,
                                                matched: V3Match::Admin,
                                                unclassified: false,
                                            },
                                        );
                                    }
                                }
                                ReadTree::AdminParent => {
                                    let AdminPosting(_, name, _, block) =
                                        decode_value(value.clone())?;
                                    let lookup = &division_targets.as_ref().unwrap()[&task.prefix];
                                    let targets = lookup.targets.iter().map(|target| {
                                        (target.name.as_str(), target.parents, target.end)
                                    });
                                    if let Some(end) =
                                        admin_match_end(key, &name, targets, notation)?
                                    {
                                        record(
                                            block,
                                            RankedV3 {
                                                score: 220_000,
                                                matched: V3Match::AdminParent { end },
                                                unclassified: false,
                                            },
                                        );
                                    }
                                }
                                ReadTree::AddressStreet => {
                                    let StreetPosting(_, street_id, block) =
                                        decode_value(value.clone())?;
                                    matched_street = true;
                                    record(
                                        block,
                                        RankedV3 {
                                            score: 200_000,
                                            matched: V3Match::Street,
                                            unclassified: false,
                                        },
                                    );
                                    let root =
                                        self.sections[task.section].v3.as_ref().unwrap().address;
                                    for number in street_hypotheses
                                        .iter()
                                        .filter(|(prefix, _)| *prefix == task.prefix)
                                        .filter_map(|(_, item)| item.number.as_ref())
                                    {
                                        for value in [&number.index_key, &number.part.key] {
                                            let path = format!(
                                                "1/{}/",
                                                crate::key(["num", &street_id, value])
                                            );
                                            let mut request = TreeRead::new(
                                                ReadTree::AddressNumber,
                                                task.section,
                                                path,
                                                root,
                                            );
                                            request.priority = task.priority;
                                            if pages.contains_key(&root.root) {
                                                frontier.insert(request);
                                            } else {
                                                pending.insert(request);
                                            }
                                        }
                                    }
                                }
                                ReadTree::AddressNumber => {
                                    record(
                                        decode_value(value.clone())?,
                                        RankedV3 {
                                            score: 300_000,
                                            matched: V3Match::Number,
                                            unclassified: false,
                                        },
                                    );
                                }
                                ReadTree::GramCount if key == &task.prefix => {
                                    counts.insert(
                                        (task.section, key.clone()),
                                        decode_value(value.clone())?,
                                    );
                                }
                                ReadTree::GramCount => {}
                                ReadTree::Gram => {
                                    let GramPosting(alias, block, kind, support, priority) =
                                        decode_value(value.clone())?;
                                    // A contiguous match establishes membership in every bigram
                                    // posting without reading additional high-frequency pages.
                                    if alias.contains(&query) {
                                        record(
                                            block,
                                            RankedV3 {
                                                score: name_rank(false, &kind, support, priority),
                                                matched: V3Match::Name {
                                                    relation: MatchRelation::Related,
                                                    level: MatchLevel::Poi,
                                                },
                                                unclassified: false,
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                    Some(_) => {
                        return Err(crate::invalid("OGX tree height does not match page type"));
                    }
                    None => {
                        truncated = true;
                        name_truncated |= matches!(
                            task.kind,
                            ReadTree::Name | ReadTree::Admin | ReadTree::AdminParent
                        );
                        address_truncated |=
                            matches!(task.kind, ReadTree::AddressStreet | ReadTree::AddressNumber);
                    }
                }
            }
            if pending.is_empty() && candidates.is_empty() && !name_truncated {
                if structured && !matched_street && !address_truncated && division_targets.is_none()
                {
                    let targets = division_parent_targets(&parsed, text, notation);
                    if !targets.is_empty() {
                        assert!(budget.reserve_documents(4));
                    }
                    for (section, index) in self.sections.iter().enumerate() {
                        let admin = index.v3.as_ref().unwrap().admin;
                        for (prefix, lookup) in &targets {
                            let mut task = TreeRead::new(
                                ReadTree::AdminParent,
                                section,
                                prefix.clone(),
                                admin,
                            );
                            task.priority = lookup.priority;
                            pending.insert(task);
                        }
                    }
                    division_targets = Some(targets);
                }
                if !pending.is_empty() {
                    continue;
                }
                if !grams.is_empty() {
                    assert!(budget.reserve_documents(4));
                    let grams = std::mem::take(&mut grams);
                    for (section, index) in self.sections.iter().enumerate() {
                        for gram in &grams {
                            pending.insert(TreeRead::new(
                                ReadTree::GramCount,
                                section,
                                format!("0/{}", key([gram.as_str()])),
                                index.v3.as_ref().unwrap().grams,
                            ));
                        }
                    }
                } else if !counts.is_empty() {
                    let counts = std::mem::take(&mut counts);
                    for (section, index) in self.sections.iter().enumerate() {
                        let Some(((_, count_key), _)) = counts
                            .iter()
                            .filter(|((owner, _), _)| *owner == section)
                            .min_by_key(|(_, count)| *count)
                        else {
                            continue;
                        };
                        pending.insert(TreeRead::new(
                            ReadTree::Gram,
                            section,
                            format!("1/{}/", &count_key[2..]),
                            index.v3.as_ref().unwrap().grams,
                        ));
                    }
                }
            }
        }

        address_truncated |= pending
            .iter()
            .any(|task| matches!(task.kind, ReadTree::AddressStreet | ReadTree::AddressNumber));
        if numbered && !address_truncated {
            candidates.retain(|_, candidate| {
                matches!(
                    candidate.matched,
                    V3Match::Number | V3Match::AdminParent { .. }
                )
            });
        }
        if let Some(deepest) = candidates
            .values()
            .filter_map(|candidate| match candidate.matched {
                V3Match::AdminParent { end } => Some(end),
                _ => None,
            })
            .max()
        {
            candidates.retain(|_, candidate| {
                matches!(candidate.matched, V3Match::AdminParent { end } if end == deepest)
            });
        }
        let mut candidates: Vec<_> = candidates.into_iter().collect();
        candidates.sort_unstable_by_key(|(block, candidate)| (Reverse(candidate.score), *block));
        let mut cap = cap.min(candidates.len());
        while !budget.reserve_documents(cap) {
            cap -= 1;
        }
        truncated |= !pending.is_empty() || candidates.len() > cap;
        let candidates = select_v3_documents(candidates, cap);
        let blocks: Vec<_> = candidates.iter().map(|(block, _)| *block).collect();
        budget.prefetch(&self.store, &blocks, BlockKind::Document, V3_SEARCH_STAGES)?;
        let mut hits = Vec::new();
        for (block, candidate) in candidates {
            let Some(document): Option<Document> =
                budget.read(&self.store, block, BlockKind::Document, V3_SEARCH_STAGES)?
            else {
                truncated = true;
                continue;
            };
            validate_document(&document)?;
            let mut summary = document.summary.clone();
            let mut score = f64::from(candidate.score) / 1_000.0;
            let match_info = match candidate.matched {
                V3Match::Number | V3Match::Admin => {
                    let Some((matched, authority)) =
                        verify_address(&document, &parsed, text, notation)
                    else {
                        continue;
                    };
                    score += authority;
                    matched
                }
                V3Match::AdminParent { end } => MatchInfo {
                    level: division_level(&summary.name),
                    relation: MatchRelation::Parent,
                    unmatched_tail: text[end..].trim_start().to_owned(),
                    point_source: point_source(&summary),
                    postcode_status: if parsed.postcode.is_some() {
                        PostcodeStatus::Unverified
                    } else {
                        PostcodeStatus::Absent
                    },
                },
                V3Match::Street => {
                    let mut street_query = parsed.clone();
                    let raw = document
                        .raw_address
                        .as_ref()
                        .and_then(|raw| raw["street"].as_str())
                        .map(|street| notation.compact(street));
                    let mut town_label = None;
                    for item in &mut street_query.hypotheses {
                        if let Some(raw) = raw.as_deref()
                            && let Some(stem) = crate::chome_stem(raw)
                            && let Some(street) = &item.street
                            && (street.key == stem
                                || stem
                                    .strip_prefix("大字")
                                    .or_else(|| stem.strip_prefix('字'))
                                    == Some(street.key.as_str()))
                        {
                            item.street_prefix = true;
                            item.street.as_mut().unwrap().key = stem.to_owned();
                            town_label = Some(stem);
                        }
                        if let Some(number) = item.number.take() {
                            item.unmatched_tail.start = number.part.span.start;
                        }
                    }
                    let Some((mut matched, _)) =
                        verify_address(&document, &street_query, text, notation)
                    else {
                        continue;
                    };
                    matched.point_source = PointSource::StreetRepresentative;
                    if let Some(raw) = document.raw_address.as_ref() {
                        summary.name = address_street_label(raw);
                        if let (Some(stem), Some(street)) = (town_label, raw["street"].as_str())
                            && let Some(parent) = summary.name.strip_suffix(street)
                        {
                            summary.name = format!("{parent}{stem}");
                        }
                    }
                    summary.entity.representative_method =
                        Some(RepresentativeMethod::StreetRepresentative);
                    matched
                }
                V3Match::Name {
                    relation,
                    mut level,
                } => {
                    score *= 0.55;
                    if summary.kind == "division" {
                        level = division_level(&summary.name);
                    }
                    MatchInfo {
                        level,
                        relation,
                        unmatched_tail: String::new(),
                        point_source: point_source(&summary),
                        postcode_status: PostcodeStatus::Absent,
                    }
                }
            };
            hits.push(Hit {
                score,
                summary,
                document: Some(document),
                match_info: Some(match_info),
            });
        }
        if hits.iter().any(|hit| {
            hit.match_info
                .as_ref()
                .is_some_and(|m| m.level == MatchLevel::Block)
        }) {
            hits.retain(|hit| {
                hit.match_info
                    .as_ref()
                    .is_some_and(|m| m.level == MatchLevel::Block)
            });
        }
        rerank_v3_hits(&mut hits, text, &intent, focus, notation);
        Ok(SearchResult {
            hits,
            meta: SearchMeta {
                truncated,
                io: budget.usage(),
            },
        })
    }

    fn v3_budget(&self, document_slots: usize) -> IoBudget {
        let mut budget = IoBudget::new(20, 4 * 1024 * 1024, 12 * 1024 * 1024, V3_SEARCH_STAGES);
        budget.sections(&self.ranges);
        assert!(budget.reserve_documents(document_slots));
        budget
    }

    fn nearest_category(&self, label: &str, focus: [f64; 2]) -> io::Result<SearchResult> {
        let mut heap = BinaryHeap::new();
        for (section, roots) in self
            .sections
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.v3.as_ref().map(|r| (i, r)))
        {
            for slug in roots.label_slugs.get(label).into_iter().flatten() {
                heap.push(Reverse((Distance(0.0), section, roots.spatial_roots[slug])));
            }
        }
        let mut budget = self.v3_budget(SEARCH_LIMIT);
        let mut nearest = BTreeMap::<(usize, BlockRef), (Distance, u8)>::new();
        let mut truncated = false;
        let mut visited = BTreeSet::new();
        for stage in 1..5 {
            let cutoff = nth_distance(&nearest);
            let mut batch = Vec::new();
            let available = 10_usize.saturating_sub(budget.usage().physical_reads);
            let limit = if stage < 3 {
                available.div_ceil(2)
            } else {
                available
            };
            while batch.len() < limit
                && heap
                    .peek()
                    .is_some_and(|Reverse((lower, _, _))| lower.0 <= cutoff)
            {
                let Reverse(candidate) = heap.pop().unwrap();
                if visited.insert(candidate.2) {
                    batch.push(candidate);
                }
            }
            if batch.is_empty() {
                break;
            }
            let blocks: Vec<_> = batch.iter().map(|(_, _, block)| *block).collect();
            budget.prefetch(&self.store, &blocks, BlockKind::Index, stage)?;
            for (_, section, block) in batch {
                let Some(raw) = budget.read_bytes(&self.store, block, BlockKind::Index, stage)?
                else {
                    truncated = true;
                    continue;
                };
                match SpatialPage::decode(&raw)? {
                    SpatialPage::Branch(children) => {
                        for child in children {
                            budget.child(block, child.block, PAGE_LIMIT)?;
                            if child.block.offset >= block.offset {
                                return Err(crate::invalid("invalid OGX spatial child order"));
                            }
                            let lower = spherical_bbox_lower_bound(focus, child.bounds);
                            heap.push(Reverse((Distance(lower), section, child.block)));
                        }
                    }
                    SpatialPage::Leaf(points) => {
                        for entry in points {
                            budget.child(block, entry.document, DOCUMENT_EXPANDED_LIMIT)?;
                            if entry.status == 2 {
                                continue;
                            }
                            let distance = Distance(haversine_km(focus, entry.point));
                            nearest
                                .entry((section, entry.document))
                                .and_modify(|row| row.1 |= entry.evidence)
                                .or_insert((distance, entry.evidence));
                        }
                    }
                }
            }
        }
        let cutoff = nth_distance(&nearest);
        truncated |= heap
            .peek()
            .is_some_and(|Reverse((lower, _, _))| lower.0 <= cutoff);
        let mut ranked: Vec<_> = nearest.into_iter().collect();
        ranked.sort_unstable_by_key(|&(id, (distance, evidence))| {
            (distance, Reverse(evidence_rank(evidence)), id)
        });
        ranked.truncate(SEARCH_LIMIT);
        let blocks: Vec<_> = ranked.iter().map(|((_, block), _)| *block).collect();
        budget.prefetch(&self.store, &blocks, BlockKind::Document, 5)?;
        let mut hits = Vec::new();
        for ((_, block), (Distance(distance), _)) in ranked {
            let Some(document): Option<Document> =
                budget.read(&self.store, block, BlockKind::Document, 5)?
            else {
                truncated = true;
                continue;
            };
            validate_document(&document)?;
            hits.push(Hit {
                summary: document.summary.clone(),
                score: -distance,
                document: Some(document),
                match_info: Some(MatchInfo {
                    level: MatchLevel::Category,
                    relation: MatchRelation::Exact,
                    unmatched_tail: String::new(),
                    point_source: PointSource::PlacePoint,
                    postcode_status: PostcodeStatus::Absent,
                }),
            });
        }
        Ok(SearchResult {
            hits,
            meta: SearchMeta {
                truncated,
                io: budget.usage(),
            },
        })
    }
}

fn decode_value<T: serde::de::DeserializeOwned>(value: Value) -> io::Result<T> {
    serde_json::from_value(value).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn validate_leaf(budget: &IoBudget, task: &TreeRead, rows: &[(String, Value)]) -> io::Result<()> {
    for (key, value) in rows {
        if key.starts_with("0/") {
            let count: u64 = decode_value(value.clone())?;
            if count == 0 {
                return Err(crate::invalid("invalid OGX posting count"));
            }
            continue;
        }
        let reference = match task.kind {
            ReadTree::Admin | ReadTree::AdminParent => {
                decode_value::<AdminPosting>(value.clone())?.3
            }
            ReadTree::Name => decode_value::<NamePosting>(value.clone())?.0,
            ReadTree::Gram | ReadTree::GramCount => decode_value::<GramPosting>(value.clone())?.1,
            ReadTree::AddressStreet | ReadTree::AddressNumber => {
                if key.starts_with("1/616c696173/") {
                    decode_value::<StreetPosting>(value.clone())?.2
                } else if key.starts_with("1/6e756d/") {
                    decode_value(value.clone())?
                } else {
                    return Err(crate::invalid("invalid OGX address key namespace"));
                }
            }
        };
        budget.child(task.block, reference, DOCUMENT_EXPANDED_LIMIT)?;
    }
    Ok(())
}

fn validate_document(document: &Document) -> io::Result<()> {
    if !crate::valid_point(document.summary.point)
        || document
            .details
            .source_point
            .is_some_and(|p| !crate::valid_point(p))
        || [document.details.land_bbox, document.details.bbox]
            .into_iter()
            .flatten()
            .any(|[w, s, e, n]| {
                !crate::valid_point([w, s]) || !crate::valid_point([e, n]) || w > e || s > n
            })
    {
        return Err(crate::invalid("invalid OGX document coordinates"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Distance(f64);

impl Eq for Distance {}
impl Ord for Distance {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}
impl PartialOrd for Distance {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn nth_distance(points: &BTreeMap<(usize, BlockRef), (Distance, u8)>) -> f64 {
    if points.len() < SEARCH_LIMIT {
        return f64::INFINITY;
    }
    let mut best = BinaryHeap::with_capacity(SEARCH_LIMIT + 1);
    for &(distance, _) in points.values() {
        best.push(distance);
        if best.len() > SEARCH_LIMIT {
            best.pop();
        }
    }
    best.peek().unwrap().0
}

fn evidence_rank(bits: u8) -> u8 {
    ((bits & 2) << 2) | ((bits & 1) << 2) | ((bits & 4) >> 1) | ((bits & 8) >> 3)
}

fn spherical_bbox_lower_bound([lon, lat]: [f64; 2], bounds: [i32; 4]) -> f64 {
    let [w, s, e, n] = bounds.map(|v| f64::from(v) / 1e7);
    let longitude_gap = [-360.0, 0.0, 360.0]
        .into_iter()
        .map(|shift| {
            let projected = lon + shift;
            (projected - projected.clamp(w, e)).abs()
        })
        .fold(f64::INFINITY, f64::min)
        .to_radians();
    let latitude = lat.to_radians();
    let (a, b) = (latitude.sin(), latitude.cos() * longitude_gap.cos());
    let (south, north) = (s.to_radians(), n.to_radians());
    let optimum = a.atan2(b).clamp(south, north);
    let dot = |y: f64| a * y.sin() + b * y.cos();
    let maximum = dot(south).max(dot(north)).max(dot(optimum));
    // Keep the floating-point result conservative near a coincident point.
    (maximum + 4.0 * f64::EPSILON).clamp(-1.0, 1.0).acos() * 6371.0
}
