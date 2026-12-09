use crate::archive::Writer;
#[cfg(test)]
use crate::records::Entry;
use geo_core::{
    BlockRef, DOCUMENT_EXPANDED_LIMIT, DOCUMENT_TRANSFER_LIMIT, Directory,
    INLINE_DIR_EXPANDED_LIMIT, INLINE_DIR_TRANSFER_LIMIT, INLINE_K, IndexRefs,
    SEARCH_DIR_EXPANDED_LIMIT, SEARCH_DIR_TRANSFER_LIMIT, Summary,
};
#[cfg(test)]
use geo_core::{
    Lexeme, LexicalChunk, POSTING_EXPANDED_LIMIT, Posting, PostingBlock, SHORT_BLOCK_LIMIT,
    TownChunk, town_prefix_key,
};
#[cfg(test)]
use geo_text_norm::Town;
use geo_text_norm::TownDictionary;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[cfg(test)]
pub(crate) const POSTING_BLOCK_ROWS: usize = 64;
#[cfg(test)]
pub(crate) const MAX_POSTING_BLOCKS_PER_TERM: usize = 256;
#[cfg(test)]
pub(crate) const TOWN_INLINE_THRESHOLD: usize = 500;

#[cfg(test)]
pub(crate) const TOWN_CHUNK_LIMIT: usize = 1024 * 1024;

#[cfg(test)]
pub(crate) fn write_town_directory(
    writer: &mut Writer,
    dictionary: &TownDictionary,
    _short_limit: usize,
) -> io::Result<Option<BlockRef>> {
    if dictionary.entries().len() <= TOWN_INLINE_THRESHOLD {
        return Ok(None);
    }
    let mut buckets: BTreeMap<String, Vec<Town>> = BTreeMap::new();
    for town in dictionary.entries() {
        let mut keys = BTreeSet::new();
        // Index by town name and narrowest municipality so mega-prefectures don't create giant buckets
        if let Some(last_muni) = town.municipality.last() {
            let k = town_prefix_key(last_muni);
            if !k.is_empty() {
                keys.insert(k);
            }
        }
        let k = town_prefix_key(&town.name);
        if !k.is_empty() {
            keys.insert(k);
        }
        for k in keys {
            buckets.entry(k).or_default().push(town.clone());
        }
    }
    // Cap any individual bucket at 2000 towns so every block stays compact (< 256 KiB)
    for list in buckets.values_mut() {
        if list.len() > 2000 {
            list.truncate(2000);
        }
    }
    let rows: TownChunk = buckets.into_iter().collect();
    let town_chunks = writer.sorted_blocks(&rows, TOWN_CHUNK_LIMIT)?;
    let block = writer.block(
        &town_chunks,
        INLINE_DIR_TRANSFER_LIMIT,
        INLINE_DIR_EXPANDED_LIMIT,
    )?;
    Ok(Some(block))
}

#[cfg(test)]
pub(crate) fn write_index(
    writer: &mut Writer,
    entries: Vec<Entry>,
    dictionary: TownDictionary,
    short_limit: usize,
) -> io::Result<IndexRefs> {
    let mut postings = BTreeMap::<String, Vec<(usize, i32)>>::new();
    let mut inline = BTreeMap::<String, BTreeMap<usize, i32>>::new();
    for (index, entry) in entries.iter().enumerate() {
        let mut weights = BTreeMap::<&str, i32>::new();
        for (label, weight) in &entry.labels {
            for word in std::iter::once(label.as_str()).chain(label.split_whitespace()) {
                weights
                    .entry(word)
                    .and_modify(|current| *current = (*current).max(*weight))
                    .or_insert(*weight);
            }
            for (prefix, score) in entry.inline_prefixes(label, *weight) {
                inline
                    .entry(prefix.to_owned())
                    .or_default()
                    .entry(index)
                    .and_modify(|current| *current = (*current).max(score))
                    .or_insert(score);
            }
        }
        for (word, weight) in weights {
            postings
                .entry(word.to_owned())
                .or_default()
                .push((index, entry.score + weight));
        }
    }

    let mut doc_terms = vec![BTreeSet::<u32>::new(); entries.len()];
    for (lexeme_id, rows) in postings.values().enumerate() {
        let id = u32::try_from(lexeme_id).map_err(io::Error::other)?;
        for &(index, _) in rows {
            doc_terms[index].insert(id);
        }
    }
    let doc_terms: Vec<Vec<u32>> = doc_terms
        .into_iter()
        .map(|terms| terms.into_iter().collect())
        .collect();
    let mut blocks = Vec::with_capacity(entries.len());
    for entry in &entries {
        blocks.push(writer.block(
            &entry.document,
            DOCUMENT_TRANSFER_LIMIT,
            DOCUMENT_EXPANDED_LIMIT,
        )?);
    }

    let mut terms = LexicalChunk::with_capacity(postings.len());
    for (index, (word, mut rows)) in postings.into_iter().enumerate() {
        rows.sort_unstable_by(|(a_doc, a_score), (b_doc, b_score)| {
            b_score.cmp(a_score).then_with(|| a_doc.cmp(b_doc))
        });
        let mut postings = Vec::new();
        for chunk in rows
            .chunks(POSTING_BLOCK_ROWS)
            .take(MAX_POSTING_BLOCKS_PER_TERM)
        {
            let chunk: Vec<_> = chunk
                .iter()
                .map(|&(doc, score)| Posting {
                    document: blocks[doc],
                    point: entries[doc].document.summary.point,
                    terms: doc_terms[doc].clone(),
                    score,
                })
                .collect();
            let block = writer.block(&chunk, SHORT_BLOCK_LIMIT, POSTING_EXPANDED_LIMIT)?;
            postings.push(PostingBlock {
                block,
                max_score: chunk[0].score,
            });
        }
        terms.push((
            word,
            Lexeme {
                id: index as u32,
                blocks: postings,
                count: rows.len(),
            },
        ));
    }

    let chunks = writer.sorted_blocks(&terms, short_limit)?;
    let towns = write_town_directory(writer, &dictionary, short_limit)?;
    let inline_dict = if towns.is_some() {
        TownDictionary::default()
    } else {
        dictionary
    };
    let mut prefixes = Vec::with_capacity(inline.len());
    for (prefix, rows) in inline {
        let mut rows: Vec<_> = rows
            .into_iter()
            .map(|(index, score)| (score, index))
            .collect();
        rows.sort_unstable_by(|(a_score, a_index), (b_score, b_index)| {
            b_score.cmp(a_score).then_with(|| a_index.cmp(b_index))
        });
        let items: Vec<(i32, &Summary)> = rows
            .into_iter()
            .take(INLINE_K)
            .map(|(score, index)| (score, &entries[index].document.summary))
            .collect();
        prefixes.push((prefix, items));
    }
    let prefix_refs = writer.sorted_blocks(&prefixes, short_limit)?;

    Ok(IndexRefs {
        v3: None,
        search: writer.block(
            &Directory {
                chunks,
                dictionary: inline_dict,
                towns,
            },
            SEARCH_DIR_TRANSFER_LIMIT,
            SEARCH_DIR_EXPANDED_LIMIT,
        )?,
        inline: writer.block(
            &prefix_refs,
            INLINE_DIR_TRANSFER_LIMIT,
            INLINE_DIR_EXPANDED_LIMIT,
        )?,
    })
}

use crate::stream::{Runs, Workspace};
use geo_core::{
    AdminPosting, ChunkDirectory, Document, GramPosting, NamePosting, PAGE_LIMIT, SPATIAL_ROWS,
    SpatialChild, SpatialPage, SpatialPoint, StreetPosting, TreeRoot, V3Roots, bigrams, key,
    morton_order, name_rank, reading_key,
};
use overture_schema::Feature;
use serde_json::Value;

const ROW_BUFFER: usize = 48 * 1024 * 1024;
const RAW_PAGE_TARGET: usize = PAGE_LIMIT - 512;

pub(crate) struct V3IndexWriter<'a> {
    admin: Runs<'a, Value>,
    address: Runs<'a, Value>,
    names: Runs<'a, Value>,
    grams: Runs<'a, Value>,
    inline: Runs<'a, (i32, Summary)>,
    spatial: Runs<'a, SpatialPoint>,
    streets: BTreeMap<String, StreetRepresentative>,
    edges: BTreeSet<(String, String)>,
}

struct StreetRepresentative {
    distance: f64,
    document: BlockRef,
    name: String,
    street_id: String,
    label: String,
    area: String,
    parents: Vec<String>,
}

impl<'a> V3IndexWriter<'a> {
    pub(crate) fn new(workspace: &'a Workspace) -> Self {
        Self {
            admin: Runs::new(workspace, ROW_BUFFER),
            address: Runs::new(workspace, ROW_BUFFER),
            names: Runs::new(workspace, ROW_BUFFER),
            grams: Runs::new(workspace, 256 * 1024 * 1024),
            inline: Runs::new(workspace, ROW_BUFFER),
            spatial: Runs::new(workspace, ROW_BUFFER),
            streets: BTreeMap::new(),
            edges: BTreeSet::new(),
        }
    }

    pub(crate) fn document(
        &mut self,
        writer: &mut Writer,
        feature: &Feature,
        document: &Document,
        centers: Vec<(String, String, [f64; 2])>,
        support: u32,
        perspective: Option<&str>,
    ) -> io::Result<()> {
        let doc_ref = writer.block(document, DOCUMENT_TRANSFER_LIMIT, DOCUMENT_EXPANDED_LIMIT)?;
        let summary = &document.summary;
        let id = &summary.id;
        if let Feature::Address(address) = feature {
            if let (Some(street), Some(area), Some(name)) = (
                &document.details.street_id,
                &document.details.area_id,
                &address.street,
            ) {
                if let Some(number) = address.number.as_deref().filter(|s| !s.trim().is_empty()) {
                    let raw = geo_core::compact_address_key(number);
                    let normal = geo_text_norm::normalize_address_number(number);
                    for number in
                        std::iter::once(&raw).chain(normal.as_ref().filter(|n| *n != &raw))
                    {
                        self.address
                            .push(format!("1/{}", key(["num", street, number, id])), &doc_ref)?;
                    }
                }
                for (group, label, center) in centers {
                    let point = summary.point;
                    let distance = ((point[0] - center[0]) * center[1].to_radians().cos())
                        .hypot(point[1] - center[1]);
                    if self
                        .streets
                        .get(&group)
                        .is_none_or(|rep| distance < rep.distance)
                    {
                        self.streets.insert(
                            group,
                            StreetRepresentative {
                                distance,
                                document: doc_ref,
                                name: name.clone(),
                                street_id: street.clone(),
                                label,
                                area: area.clone(),
                                parents: document.admin_hierarchy.clone(),
                            },
                        );
                    }
                }
            }
            return Ok(());
        }

        let priority = type_priority(feature, &summary.name);
        let mut prefixes = BTreeMap::new();
        let mut admin_posted = BTreeSet::new();
        for (i, alias) in crate::records::aliases(feature, document, perspective)
            .into_iter()
            .enumerate()
        {
            let alias_id = i.to_string();
            self.names.push(
                format!("1/{}", key([alias.key.as_str(), id, &alias_id])),
                &NamePosting(
                    doc_ref,
                    alias.raw.clone(),
                    alias.language.clone(),
                    alias.kind.clone(),
                    summary.entity.category.clone(),
                    support,
                    priority,
                ),
            )?;
            for end in alias
                .key
                .char_indices()
                .take(3)
                .map(|(i, ch)| i + ch.len_utf8())
            {
                let score = name_rank(end == alias.key.len(), &alias.kind, support, priority);
                prefixes
                    .entry(alias.key[..end].to_owned())
                    .and_modify(|old: &mut i32| *old = (*old).max(score))
                    .or_insert(score);
            }
            if let Feature::Division(division) = feature {
                if admin_posted.insert(alias.key.clone()) {
                    self.admin.push(
                        format!(
                            "1/{}",
                            key([alias.key.as_str(), &document.admin_hierarchy.join("/"), id])
                        ),
                        &AdminPosting(
                            division.subtype.clone(),
                            summary.name.clone(),
                            document.details.parent_ids.clone(),
                            doc_ref,
                        ),
                    )?;
                }
            } else if summary.kind == "place" {
                for (j, boundary) in name_boundaries(&alias.key).into_iter().enumerate() {
                    let token = format!("{i}-{j}");
                    self.names.push(
                        format!("1/{}", key([boundary.as_str(), id, &token])),
                        &NamePosting(
                            doc_ref,
                            alias.raw.clone(),
                            alias.language.clone(),
                            "boundary".into(),
                            summary.entity.category.clone(),
                            support,
                            priority,
                        ),
                    )?;
                }
                // Latin phrases already have word boundaries. Reserve substring postings for CJK aliases.
                if alias.key.chars().any(is_cjk) {
                    for gram in bigrams(&alias.key) {
                        self.grams.push(
                            format!("1/{}", key([gram.as_str(), id, &alias_id])),
                            &GramPosting(
                                alias.key.clone(),
                                doc_ref,
                                alias.kind.clone(),
                                support,
                                priority,
                            ),
                        )?;
                    }
                }
            }
        }
        for (prefix, score) in prefixes {
            self.inline
                .push(key([prefix.as_str(), id]), &(score, summary))?;
        }

        if let Feature::Place(place) = feature {
            if let Some(taxonomy) = &place.taxonomy {
                self.edges.extend(
                    taxonomy
                        .hierarchy
                        .windows(2)
                        .map(|p| (p[0].clone(), p[1].clone())),
                );
            }
            let (cell, local) = morton_order(summary.point);
            let status = match summary.operating_status.as_deref() {
                Some("open") => 1,
                Some("temporarily_closed") => 2,
                _ => 0,
            };
            for (slug, &evidence) in &document.details.categories {
                let alias_id = "category";
                let alias_key = format!("1/{}", key([slug, id, alias_id]));
                self.names.push(
                    alias_key,
                    &NamePosting(
                        doc_ref,
                        slug.clone(),
                        None,
                        "category".into(),
                        Some(slug.clone()),
                        support,
                        category_priority(evidence, status),
                    ),
                )?;
                self.spatial.push(
                    format!(
                        "{}/{}",
                        key([slug.as_str()]),
                        format_args!("{cell:08x}{local:08x}{:016x}", doc_ref.offset)
                    ),
                    &SpatialPoint {
                        cell,
                        point: summary.point,
                        document: doc_ref,
                        evidence,
                        status,
                    },
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn finish(mut self, writer: &mut Writer) -> io::Result<IndexRefs> {
        for representative in std::mem::take(&mut self.streets).into_values() {
            let StreetRepresentative {
                document,
                name,
                street_id,
                label,
                area,
                parents,
                ..
            } = representative;
            let mut regional_keys = BTreeSet::from([area]);
            for start in 0..parents.len() {
                let parent = parents[start..].concat();
                regional_keys.insert(geo_core::compact_address_key(&parent));
                // Some imports store county and municipality in a single level.
                if let Some((_, municipality)) = parent.split_once('郡') {
                    regional_keys.insert(geo_core::compact_address_key(municipality));
                }
            }
            regional_keys.insert(String::new());
            let canonical = geo_core::compact_address_key(&label);
            let mut aliases = BTreeSet::from([canonical.clone()]);
            let stripped = canonical
                .strip_prefix("大字")
                .or_else(|| canonical.strip_prefix('字'))
                .filter(|s| !s.is_empty());
            aliases.extend(stripped.map(str::to_owned));
            let mut posting = |region: &str, alias: &str| {
                self.address.push(
                    format!("1/{}", key(["alias", region, alias, &street_id])),
                    &StreetPosting(name.clone(), street_id.clone(), document),
                )
            };
            for region in &regional_keys {
                for alias in &aliases {
                    posting(region, alias)?;
                }
            }
        }
        let (admin, _) = measured("admin", writer, |writer| {
            write_tree(writer, &mut self.admin, 2, |_| true)
        })?;
        let (address, address_directory) = measured("address", writer, |writer| {
            write_tree(writer, &mut self.address, 1, |key| {
                key.starts_with("1/616c696173/") // "alias"
            })
        })?;
        let (names, _) = measured("names", writer, |writer| {
            write_tree(writer, &mut self.names, 2, |_| true)
        })?;
        let (grams, grams_directory) = measured("grams", writer, |writer| {
            write_tree(writer, &mut self.grams, 2, |_| true)
        })?;
        let spatial_roots = measured("spatial", writer, |writer| {
            write_spatial(writer, &mut self.spatial)
        })?;
        let mut label_sets = BTreeMap::<String, BTreeSet<String>>::new();
        let mut categories = Runs::<Value>::new(self.admin_workspace(), ROW_BUFFER);
        for (id, (slug, &block)) in spatial_roots.iter().enumerate() {
            let category_id = u32::try_from(id).map_err(io::Error::other)?;
            for label in crate::records::category_labels(slug).collect::<BTreeSet<_>>() {
                let label = reading_key(&label);
                label_sets
                    .entry(label.clone())
                    .or_default()
                    .insert(slug.clone());
                categories.push(
                    format!("1/{}", key([label.as_str(), slug])),
                    &(category_id, block),
                )?;
            }
        }
        let absent: BTreeSet<_> = crate::records::CATEGORY_ALIASES
            .iter()
            .flat_map(|(_, slugs)| slugs.iter().copied())
            .filter(|slug| !spatial_roots.contains_key(*slug))
            .collect();
        if !absent.is_empty() {
            eprintln!("OGX category aliases with no indexed slug: {absent:?}");
        }
        audit_taxonomy(&self.edges);
        let (categories, _) = measured("categories", writer, |writer| {
            write_tree(writer, &mut categories, 1, |_| true)
        })?;
        let label_slugs = label_sets
            .into_iter()
            .map(|(label, slugs)| (label, slugs.into_iter().collect()))
            .collect();
        let inline = measured("inline", writer, |writer| {
            write_inline(writer, &mut self.inline)
        })?;
        let search = writer.block(
            &Directory {
                chunks: ChunkDirectory(Vec::new()),
                dictionary: TownDictionary::default(),
                towns: None,
            },
            SEARCH_DIR_TRANSFER_LIMIT,
            SEARCH_DIR_EXPANDED_LIMIT,
        )?;
        Ok(IndexRefs {
            search,
            inline,
            v3: Some(V3Roots {
                admin,
                address,
                names,
                grams,
                categories,
                label_slugs,
                spatial_roots,
                address_directory,
                grams_directory,
            }),
        })
    }

    fn admin_workspace(&self) -> &'a Workspace {
        self.admin.workspace()
    }
}

fn measured<T>(
    name: &str,
    writer: &mut Writer,
    operation: impl FnOnce(&mut Writer) -> io::Result<T>,
) -> io::Result<T> {
    let before = writer.offset;
    let raw = writer.expanded_bytes;
    let result = operation(writer)?;
    eprintln!(
        "OGX {name}: {} compressed bytes, {} expanded bytes",
        writer.offset - before,
        writer.expanded_bytes - raw
    );
    Ok(result)
}

fn audit_taxonomy(edges: &BTreeSet<(String, String)>) {
    let mut parents = BTreeMap::<&str, usize>::new();
    let mut children = BTreeMap::<&str, Vec<&str>>::new();
    for (parent, child) in edges {
        parents.entry(parent).or_default();
        *parents.entry(child).or_default() += 1;
        children.entry(parent).or_default().push(child);
    }
    let mut ready: Vec<_> = parents
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(&slug, _)| slug)
        .collect();
    while let Some(slug) = ready.pop() {
        parents.remove(slug);
        for child in children.get(slug).into_iter().flatten() {
            if let Some(count) = parents.get_mut(child) {
                *count -= 1;
                if *count == 0 {
                    ready.push(child);
                }
            }
        }
    }
    if !parents.is_empty() {
        eprintln!(
            "OGX taxonomy contains a cycle; affected slugs: {:?}",
            parents.keys().collect::<Vec<_>>()
        );
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

fn name_boundaries(alias: &str) -> BTreeSet<String> {
    let mut boundaries = BTreeSet::from([0, alias.len()]);
    let mut previous = None;
    for (i, ch) in alias.char_indices() {
        let script = match ch {
            'ぁ'..='ゟ' => 1,
            'ァ'..='ヿ' => 2,
            _ if is_cjk(ch) => 3,
            _ if ch.is_alphabetic() => 4,
            _ if ch.is_numeric() => 5,
            _ => 0,
        };
        if previous != Some(script) {
            boundaries.insert(i);
            previous = Some(script);
        }
    }
    for word in ["ドーム", "駅", "庁"] {
        for (start, _) in alias.match_indices(word) {
            boundaries.insert(start + word.len());
            if start > 0 && word != "駅" && word != "庁" {
                boundaries.insert(start);
            }
        }
    }
    let mut tokens = BTreeSet::new();
    for (i, &start) in boundaries.iter().enumerate() {
        if let Some(&end) = boundaries.iter().nth(i + 1) {
            let token =
                alias[start..end].trim_matches(|ch: char| !ch.is_alphanumeric() && !is_cjk(ch));
            if token.chars().count() >= 2 && token != alias {
                tokens.insert(token.to_owned());
            }
        }
        if start > 0 {
            let suffix =
                alias[start..].trim_matches(|ch: char| !ch.is_alphanumeric() && !is_cjk(ch));
            if suffix.chars().count() >= 2 && suffix != alias {
                tokens.insert(suffix.to_owned());
            }
        }
    }
    tokens
}

pub(crate) fn support_cell(place: &overture_schema::Place) -> Option<(String, i32, i32)> {
    let name = reading_key(place.names.as_ref()?.primary.as_deref()?);
    let core = crate::records::station_core(&name)
        .or_else(|| name.split([' ', '(']).next())
        .filter(|s| !s.is_empty())?;
    let overture_schema::Geometry::Point([lon, lat]) = place.common.geometry else {
        return None;
    };
    Some((
        core.to_owned(),
        (lon * 500.0).floor() as i32,
        (lat * 500.0).floor() as i32,
    ))
}

pub(crate) fn spatial_support(
    place: &overture_schema::Place,
    cells: &BTreeMap<(String, i32, i32), u32>,
) -> u32 {
    let Some((core, x, y)) = support_cell(place) else {
        return 0;
    };
    let mut support = 0;
    for dx in -1_i32..=1 {
        for dy in -1_i32..=1 {
            let count = cells
                .get(&(core.clone(), x + dx, y + dy))
                .copied()
                .unwrap_or(0);
            support += count.min(20) * (4 - dx.abs() as u32 - dy.abs() as u32);
        }
    }
    support.saturating_sub(4).min(99)
}

fn category_priority(evidence: u8, status: u8) -> i32 {
    let confidence = match evidence {
        bits if bits & 2 != 0 => 140,
        bits if bits & 1 != 0 => 100,
        bits if bits & 4 != 0 => 40,
        _ => 20,
    };
    confidence
        + match status {
            1 => 5,
            2 => -170,
            _ => 0,
        }
}

fn type_priority(feature: &Feature, name: &str) -> i32 {
    match feature {
        Feature::Division(d) => {
            let subtype = match d.subtype.as_str() {
                "country" => 190,
                "region" | "dependency" => 155,
                "locality" | "localadmin" | "borough" | "county" => 110,
                "macrohood" => 42,
                _ => 20,
            };
            subtype + d.population.unwrap_or(0).saturating_add(1).ilog10() as i32 * 3
        }
        Feature::Place(p) => {
            const INSTITUTIONAL_PRIORITY: i32 = 175;
            let basic = p.basic_category.as_deref();
            let primary = p.taxonomy.as_ref().map(|t| t.primary.as_str()).or(basic);
            let normalized = geo_text_norm::normalize(name);
            let subfacility = [
                "出張所",
                "売店",
                "改札",
                "ホーム",
                "出口",
                "入口",
                "atm",
                "食堂",
                "展望室",
                "通路",
                "コンコース",
                "番線",
                "北口",
                "南口",
                "東口",
                "西口",
            ]
            .iter()
            .any(|part| normalized.contains(part));
            let authority = if subfacility {
                -120
            } else if [primary, basic].contains(&Some("train_station"))
                && let Some(station) = crate::records::station_core(&normalized)
            {
                INSTITUTIONAL_PRIORITY + 5 * i32::from(station == normalized)
            } else if primary == Some("community_and_government")
                || [primary, basic].into_iter().flatten().any(|slug| {
                    matches!(
                        slug,
                        "airport"
                            | "government_office"
                            | "city_hall"
                            | "town_hall"
                            | "university"
                            | "college_university"
                            | "hospital"
                            | "landmark_and_historical_building"
                            | "historic_site"
                            | "monument"
                            | "shrine"
                            | "buddhist_temple"
                    )
                })
            {
                INSTITUTIONAL_PRIORITY
            } else {
                35
            };
            authority
                + match p.operating_status.as_deref() {
                    Some("temporarily_closed") => -130,
                    Some("open") => 6,
                    _ => 0,
                }
        }
        _ => 0,
    }
}

#[cfg(test)]
mod priority_tests {
    use super::type_priority;
    use serde_json::json;

    #[test]
    fn facility_authority_comes_from_taxonomy_and_structural_markers() {
        let priority = |name: &str, category: &str| {
            let feature = overture_schema::parse_fixtures(
                &json!({
                    "id":"test","type":"place","names":{"primary":name},
                    "taxonomy":{"primary":category,
                        "hierarchy":["community_and_government", category],
                        "alternates":["government_office"]},
                    "geometry":{"type":"Point","coordinates":[139.7,35.6]}
                })
                .to_string(),
            )
            .unwrap();
            type_priority(&feature[0], name)
        };
        for category in ["government_office", "post_office", "retail"] {
            let ordinary = priority("中央施設", category);
            for name in [
                "中央第一本庁舎",
                "中央第1本庁舎",
                "中央本庁舎",
                "中央郵便局",
            ] {
                assert_eq!(priority(name, category), ordinary, "{category} / {name}");
            }
        }
        let post_office = priority("中央郵便局", "post_office");
        assert_eq!(post_office, priority("中央施設", "retail"));
        for category in [
            "airport",
            "government_office",
            "city_hall",
            "community_and_government",
            "university",
            "college_university",
            "hospital",
            "landmark_and_historical_building",
            "historic_site",
            "monument",
            "shrine",
            "buddhist_temple",
        ] {
            assert!(priority("中央施設", category) > post_office, "{category}");
            assert!(
                priority("中央施設 売店", category) < post_office,
                "{category}"
            );
        }
        assert!(priority("中央駅", "train_station") > priority("中央駅", "retail"));
        assert_eq!(priority("中央施設", "train_station"), post_office);
    }
}

#[derive(Default)]
struct TreeWriter {
    leaves: Vec<(String, BlockRef)>,
    first_key: Option<String>,
    raw: Vec<u8>,
}

impl TreeWriter {
    fn append(
        &mut self,
        writer: &mut Writer,
        key: String,
        value: &impl serde::Serialize,
    ) -> io::Result<()> {
        let row = serde_json::to_vec(&(&key, value)).map_err(io::Error::other)?;
        if row.len() + 2 > RAW_PAGE_TARGET {
            return Err(io::Error::other("OGX tree row exceeds page limit"));
        }
        if self.raw.len() + row.len() + 2 > RAW_PAGE_TARGET {
            self.flush(writer)?;
        }
        if self.raw.is_empty() {
            self.raw.push(b'[');
            self.first_key = Some(key);
        } else {
            self.raw.push(b',');
        }
        self.raw.extend(row);
        Ok(())
    }

    fn flush(&mut self, writer: &mut Writer) -> io::Result<()> {
        if let Some(minimum) = self.first_key.take() {
            self.raw.push(b']');
            self.leaves
                .push((minimum, writer.bytes(&self.raw, PAGE_LIMIT)?));
            self.raw.clear();
        }
        Ok(())
    }

    fn finish(mut self, writer: &mut Writer) -> io::Result<(TreeRoot, Option<ChunkDirectory>)> {
        self.flush(writer)?;
        if self.leaves.is_empty() {
            return Ok((
                TreeRoot {
                    root: writer.bytes(b"[]", PAGE_LIMIT)?,
                    height: 0,
                },
                None,
            ));
        }
        let mut level = self.leaves;
        let mut height = 0;
        let mut directory = None;
        while level.len() > 1 {
            let parents = writer.sorted_blocks(&level, RAW_PAGE_TARGET)?.0;
            if parents.len() == 1 {
                directory = Some(ChunkDirectory(level));
            }
            level = parents;
            height += 1;
        }
        Ok((
            TreeRoot {
                root: level[0].1,
                height,
            },
            directory,
        ))
    }
}

fn write_tree(
    writer: &mut Writer,
    rows: &mut Runs<'_, Value>,
    suffix: usize,
    count_key: impl Fn(&str) -> bool,
) -> io::Result<(TreeRoot, Option<ChunkDirectory>)> {
    let mut tree = TreeWriter::default();
    let mut counts = rows.finish()?;
    let runs = rows.run_count();
    let mut row_count = 0_u64;
    let mut last = String::new();
    let mut count = 0_u64;
    while let Some((key, _)) = counts.raw()? {
        if !count_key(&key) {
            continue;
        }
        let end = key
            .rmatch_indices('/')
            .nth(suffix - 1)
            .map(|(i, _)| i)
            .ok_or_else(|| io::Error::other("invalid OGX posting key"))?;
        let prefix = &key[2..end];
        if prefix != last {
            if count != 0 {
                tree.append(writer, format!("0/{last}"), &count)?;
            }
            last = prefix.to_owned();
            count = 0;
        }
        count += 1;
    }
    if count != 0 {
        tree.append(writer, format!("0/{last}"), &count)?;
    }
    drop(counts);
    let mut last = String::new();
    for row in rows.finish()? {
        let (key, value) = row?;
        row_count += 1;
        if key == last {
            return Err(io::Error::other(format!("duplicate OGX tree key {key}")));
        }
        last.clone_from(&key);
        tree.append(writer, key, &value)?;
    }
    rows.clear()?;
    eprintln!("OGX tree data: {row_count} rows from {runs} sorted runs");
    tree.finish(writer)
}

fn write_inline(writer: &mut Writer, rows: &mut Runs<'_, (i32, Summary)>) -> io::Result<BlockRef> {
    let mut tree = TreeWriter::default();
    let mut last = String::new();
    let mut top = Vec::<(i32, Summary)>::new();
    for row in rows.finish()? {
        let (key, row) = row?;
        let (prefix, _) = key
            .split_once('/')
            .ok_or_else(|| io::Error::other("invalid temporary inline key"))?;
        let prefix = decode_path_part(prefix)?;
        if last != prefix {
            if !top.is_empty() {
                tree.append(writer, last, &top)?;
            }
            top.clear();
            last = prefix;
        }
        let i = top.partition_point(|(score, summary)| {
            (*score > row.0) || (*score == row.0 && summary.id < row.1.id)
        });
        if i < INLINE_K {
            top.insert(i, row);
            top.truncate(INLINE_K);
        }
    }
    if !top.is_empty() {
        tree.append(writer, last, &top)?;
    }
    rows.clear()?;
    tree.flush(writer)?;
    // Inline prefix leaves use the separate directory in both physical versions.
    writer.block(
        &ChunkDirectory(tree.leaves),
        INLINE_DIR_TRANSFER_LIMIT,
        INLINE_DIR_EXPANDED_LIMIT,
    )
}

fn decode_path_part(part: &str) -> io::Result<String> {
    let bytes = part
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let hex = |c: u8| if c <= b'9' { c - b'0' } else { c - b'a' + 10 };
            hex(pair[0]) * 16 + hex(pair[1])
        })
        .collect();
    String::from_utf8(bytes).map_err(io::Error::other)
}

fn write_spatial(
    writer: &mut Writer,
    rows: &mut Runs<'_, SpatialPoint>,
) -> io::Result<BTreeMap<String, BlockRef>> {
    let mut roots = BTreeMap::new();
    let mut slug = String::new();
    let mut points = Vec::with_capacity(SPATIAL_ROWS);
    let mut leaves = Vec::new();
    for row in rows.finish()? {
        let (key, point) = row?;
        let (next, _) = key
            .split_once('/')
            .ok_or_else(|| io::Error::other("invalid temporary spatial key"))?;
        if slug != next {
            finish_slug(writer, &slug, &mut points, &mut leaves, &mut roots)?;
            slug = next.to_owned();
        }
        if points.len() == SPATIAL_ROWS {
            leaves.push(spatial_leaf(writer, &mut points)?);
        }
        points.push(point);
    }
    finish_slug(writer, &slug, &mut points, &mut leaves, &mut roots)?;
    rows.clear()?;
    Ok(roots)
}

fn finish_slug(
    writer: &mut Writer,
    slug: &str,
    points: &mut Vec<SpatialPoint>,
    leaves: &mut Vec<SpatialChild>,
    roots: &mut BTreeMap<String, BlockRef>,
) -> io::Result<()> {
    if points.is_empty() {
        return Ok(());
    }
    leaves.push(spatial_leaf(writer, points)?);
    let mut nodes = std::mem::take(leaves);
    while nodes.len() > 1 {
        let mut parents = Vec::new();
        for chunk in nodes.chunks(SPATIAL_ROWS) {
            let bounds = chunk.iter().fold(chunk[0].bounds, |acc, n| {
                [
                    acc[0].min(n.bounds[0]),
                    acc[1].min(n.bounds[1]),
                    acc[2].max(n.bounds[2]),
                    acc[3].max(n.bounds[3]),
                ]
            });
            let block = writer.bytes(&SpatialPage::Branch(chunk.to_vec()).encode(), PAGE_LIMIT)?;
            parents.push(SpatialChild { bounds, block });
        }
        nodes = parents;
    }
    roots.insert(decode_path_part(slug)?, nodes[0].block);
    Ok(())
}

fn spatial_leaf(writer: &mut Writer, points: &mut Vec<SpatialPoint>) -> io::Result<SpatialChild> {
    let [w, s, e, n] = points.iter().fold(
        [180.0_f64, 90.0_f64, -180.0_f64, -90.0_f64],
        |bounds, row| {
            [
                bounds[0].min(row.point[0]),
                bounds[1].min(row.point[1]),
                bounds[2].max(row.point[0]),
                bounds[3].max(row.point[1]),
            ]
        },
    );
    let bounds = [
        (w * 1e7).floor() as i32,
        (s * 1e7).floor() as i32,
        (e * 1e7).ceil() as i32,
        (n * 1e7).ceil() as i32,
    ];
    let block = writer.bytes(
        &SpatialPage::Leaf(std::mem::take(points)).encode(),
        PAGE_LIMIT,
    )?;
    Ok(SpatialChild { bounds, block })
}
