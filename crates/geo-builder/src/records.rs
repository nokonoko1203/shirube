use crate::AreaSelection;
use geo_core::{Document, RepresentativeMethod, Summary, key, reading_key};
#[cfg(test)]
use geo_text_norm::{
    IndexedTownDictionary, Town, TownDictionary, normalize, normalize_address_number,
};
#[cfg(test)]
use overture_schema::Source;
use overture_schema::{Address, Division, DivisionArea, Feature, Geometry, Names, Perspectives};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
};

#[cfg(test)]
pub(crate) struct Entry {
    pub(crate) document: Document,
    pub(crate) labels: BTreeMap<String, i32>,
    pub(crate) score: i32,
    inline_bonus: i32,
}

#[cfg(test)]
impl Entry {
    fn label(&mut self, text: &str, weight: i32) {
        let label = normalize(text);
        if !label.is_empty() {
            self.labels
                .entry(label)
                .and_modify(|existing| *existing = (*existing).max(weight))
                .or_insert(weight);
        }
    }

    pub(crate) fn inline_prefixes<'a>(
        &self,
        label: &'a str,
        weight: i32,
    ) -> impl Iterator<Item = (&'a str, i32)> {
        let score = self.score + weight + self.inline_bonus;
        label.char_indices().take(3).map(move |(offset, ch)| {
            let prefix = &label[..offset + ch.len_utf8()];
            let exact_bonus = if prefix == label { 32 } else { 0 };
            (prefix, score + exact_bonus)
        })
    }
}

#[cfg(test)]
pub(crate) struct Prepared {
    pub(crate) entries: Vec<Entry>,
    #[cfg(test)]
    pub(crate) dictionary: TownDictionary,
    pub(crate) area_selections: Vec<AreaSelection>,
}

pub(crate) struct OwnedRegion {
    geometry: Geometry,
    bbox: [f64; 4],
    is_land: bool,
    perspective_rank: u8,
    hierarchy: Vec<String>,
}

pub(crate) struct SpatialRegionIndex {
    regions: Vec<OwnedRegion>,
    cells: HashMap<(i32, i32), Vec<usize>>,
    global: Vec<usize>,
}

const GRID_STEP: f64 = 0.05;
const MAX_CELLS_PER_REGION: i64 = 2048;

impl SpatialRegionIndex {
    fn new(regions: Vec<OwnedRegion>) -> Self {
        let mut cells: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        let mut global = Vec::new();
        for (idx, region) in regions.iter().enumerate() {
            let [min_x, min_y, max_x, max_y] = region.bbox;
            let gx0 = (min_x / GRID_STEP).floor() as i32;
            let gx1 = (max_x / GRID_STEP).floor() as i32;
            let gy0 = (min_y / GRID_STEP).floor() as i32;
            let gy1 = (max_y / GRID_STEP).floor() as i32;
            let count = (i64::from(gx1) - i64::from(gx0) + 1)
                .saturating_mul(i64::from(gy1) - i64::from(gy0) + 1);
            if count <= 0 || count > MAX_CELLS_PER_REGION {
                global.push(idx);
            } else {
                for gx in gx0..=gx1 {
                    for gy in gy0..=gy1 {
                        cells.entry((gx, gy)).or_default().push(idx);
                    }
                }
            }
        }
        Self {
            regions,
            cells,
            global,
        }
    }

    pub(crate) fn hierarchy_at(&self, point: [f64; 2]) -> Vec<String> {
        let gx = (point[0] / GRID_STEP).floor() as i32;
        let gy = (point[1] / GRID_STEP).floor() as i32;
        let mut best: Option<&OwnedRegion> = None;
        let mut best_key = (true, std::cmp::Reverse(0_usize), u8::MAX);

        let mut visit = |idx: usize| {
            let region = &self.regions[idx];
            if region.hierarchy.is_empty() {
                return;
            }
            let key = (
                !region.is_land,
                std::cmp::Reverse(region.hierarchy.len()),
                region.perspective_rank,
            );
            if best.is_some() && key >= best_key {
                return;
            }
            if point[0] < region.bbox[0]
                || point[0] > region.bbox[2]
                || point[1] < region.bbox[1]
                || point[1] > region.bbox[3]
            {
                return;
            }
            if contains(&region.geometry, point) {
                best = Some(region);
                best_key = key;
            }
        };

        if let Some(cell) = self.cells.get(&(gx, gy)) {
            for &idx in cell {
                visit(idx);
            }
        }
        for &idx in &self.global {
            visit(idx);
        }
        best.map_or_else(Vec::new, |region| region.hierarchy.clone())
    }
}

fn geometry_bbox(geometry: &Geometry) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut visit = |ring: &[[f64; 2]]| {
        for &[x, y] in ring {
            if x < min_x {
                min_x = x;
            }
            if y < min_y {
                min_y = y;
            }
            if x > max_x {
                max_x = x;
            }
            if y > max_y {
                max_y = y;
            }
        }
    };
    match geometry {
        Geometry::Polygon(rings) => {
            for ring in rings {
                visit(ring);
            }
        }
        Geometry::MultiPolygon(polys) => {
            for rings in polys {
                for ring in rings {
                    visit(ring);
                }
            }
        }
        _ => {}
    }
    if !min_x.is_finite() {
        [0.0, 0.0, -1.0, -1.0]
    } else {
        [min_x, min_y, max_x, max_y]
    }
}

pub(crate) struct GeoContext {
    pub(crate) region_index: SpatialRegionIndex,
    pub(crate) division_hierarchies: HashMap<String, Vec<String>>,
    #[cfg(test)]
    pub(crate) dictionary: TownDictionary,
    pub(crate) area_selections: Vec<AreaSelection>,
    land: HashMap<String, LandRepresentative>,
    parent_ids: HashMap<String, Vec<String>>,
    municipalities: HashMap<String, Option<String>>,
    pub(crate) perspective: Option<String>,
}

pub(crate) fn build_context(features: &[&Feature], perspective: Option<&str>) -> GeoContext {
    let mut divisions = BTreeMap::new();
    let mut areas: BTreeMap<&str, Vec<&DivisionArea>> = BTreeMap::new();
    for feature in features {
        match feature {
            Feature::Division(division) => {
                divisions.insert(division.common.id.as_str(), division);
            }
            Feature::DivisionArea(area) => {
                areas.entry(&area.division_id).or_default().push(area);
            }
            _ => {}
        }
    }

    let mut regions = Vec::new();
    let mut area_selections = Vec::new();
    let mut land = HashMap::new();
    for (id, mut candidates) in areas {
        let division = divisions.get(id);
        let rank = |area: &DivisionArea| {
            let viewpoints = area
                .perspectives
                .as_ref()
                .or_else(|| division?.perspectives.as_ref());
            perspective_rank(viewpoints, perspective)
        };
        candidates.sort_by_key(|area| (rank(area), !is_land(area), area.common.id.as_str()));
        if let Some(division) = division
            && let Geometry::Point(source) = division.common.geometry
            && let Some(representative) = land_representative(&candidates, rank, source)
        {
            land.insert(id.to_owned(), representative);
        }
        let selected = candidates[0];
        if candidates.len() > 1 {
            area_selections.push(AreaSelection {
                division_id: id.to_owned(),
                selected_area_id: selected.common.id.clone(),
                other_area_ids: candidates[1..]
                    .iter()
                    .map(|area| area.common.id.clone())
                    .collect(),
            });
        }
        let mut hierarchy = divisions.get(id).map_or_else(Vec::new, |division| {
            division_hierarchy(division, &divisions)
        });
        let names = divisions
            .get(id)
            .and_then(|division| division.names.as_ref())
            .or(selected.names.as_ref());
        hierarchy.extend(preferred_name(names).map(str::to_owned));
        if selected.is_land == Some(true) {
            if let Some(territorial) = candidates[1..].iter().copied().find(|area| {
                rank(area) == rank(selected)
                    && area.is_territorial == Some(true)
                    && area.is_land != Some(true)
            }) {
                let geom = territorial.common.geometry.clone();
                let bbox = geometry_bbox(&geom);
                regions.push(OwnedRegion {
                    geometry: geom,
                    bbox,
                    is_land: territorial.is_land == Some(true),
                    perspective_rank: rank(territorial),
                    hierarchy: hierarchy.clone(),
                });
            }
        }
        let geom = selected.common.geometry.clone();
        let bbox = geometry_bbox(&geom);
        regions.push(OwnedRegion {
            geometry: geom,
            bbox,
            is_land: selected.is_land == Some(true),
            perspective_rank: rank(selected),
            hierarchy,
        });
    }

    regions.sort_by(|a, b| {
        (!a.is_land)
            .cmp(&(!b.is_land))
            .then_with(|| b.hierarchy.len().cmp(&a.hierarchy.len()))
            .then_with(|| a.perspective_rank.cmp(&b.perspective_rank))
    });

    let mut division_hierarchies = HashMap::with_capacity(divisions.len());
    for (&id, &div) in &divisions {
        division_hierarchies.insert(id.to_owned(), division_hierarchy(div, &divisions));
    }

    let parent_ids: HashMap<_, _> = divisions
        .iter()
        .map(|(&id, &division)| {
            let parents = division
                .hierarchies
                .first()
                .filter(|row| !row.is_empty())
                .map(|row| {
                    row.iter()
                        .filter(|parent| parent.division_id != id)
                        .map(|parent| parent.division_id.clone())
                        .collect()
                })
                .unwrap_or_else(|| {
                    let mut parents = Vec::new();
                    let mut seen = BTreeSet::from([id]);
                    let mut parent = division.parent_division_id.as_deref();
                    while let Some(next) = parent.filter(|next| seen.insert(*next)) {
                        parents.push(next.to_owned());
                        parent = divisions
                            .get(next)
                            .and_then(|p| p.parent_division_id.as_deref());
                    }
                    parents.reverse();
                    parents
                });
            (id.to_owned(), parents)
        })
        .collect();
    let mut municipalities = HashMap::<String, Option<String>>::new();
    for (&id, &division) in &divisions {
        if !matches!(
            division.subtype.as_str(),
            "locality" | "localadmin" | "borough"
        ) {
            continue;
        }
        let Some(name) = preferred_name(division.names.as_ref()) else {
            continue;
        };
        let Some(parents) = division_hierarchies.get(id) else {
            continue;
        };
        for offset in 0..=parents.len() {
            let path =
                geo_core::compact_address_key(&format!("{}{name}", parents[offset..].concat()));
            municipalities
                .entry(path)
                .and_modify(|value| *value = None)
                .or_insert_with(|| Some(id.to_owned()));
        }
    }

    #[cfg(test)]
    let dictionary = TownDictionary::new(
        divisions
            .values()
            .filter_map(|division| {
                matches!(
                    division.subtype.as_str(),
                    "locality"
                        | "localadmin"
                        | "borough"
                        | "macrohood"
                        | "neighborhood"
                        | "microhood"
                )
                .then(|| {
                    let municipality = division_hierarchies
                        .get(&division.common.id)
                        .cloned()
                        .unwrap_or_default();
                    names(division.names.as_ref()).map(move |name| Town {
                        id: division.common.id.clone(),
                        name: name.to_owned(),
                        municipality: municipality.clone(),
                    })
                })
            })
            .flatten()
            .collect(),
    );

    GeoContext {
        region_index: SpatialRegionIndex::new(regions),
        division_hierarchies,
        #[cfg(test)]
        dictionary,
        area_selections,
        land,
        parent_ids,
        municipalities,
        perspective: perspective.map(str::to_owned),
    }
}

pub(crate) fn document_from_feature(
    feature: &Feature,
    release_id: &str,
    ctx: &GeoContext,
    legacy: bool,
) -> io::Result<Option<Document>> {
    let common = feature.common();
    let Geometry::Point(point) = common.geometry else {
        return Ok(None);
    };
    if !overture_schema::valid_coord(point) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid point {}", common.id),
        ));
    }
    let (name, kind, operating_status, confidence) = match feature {
        Feature::Division(division) => (
            preferred_name(division.names.as_ref())
                .unwrap_or(&common.id)
                .to_owned(),
            "division",
            None,
            None,
        ),
        Feature::Place(place)
            if place.operating_status.as_deref() != Some("permanently_closed") =>
        {
            (
                preferred_name(place.names.as_ref())
                    .or(place.basic_category.as_deref())
                    .unwrap_or(&common.id)
                    .to_owned(),
                "place",
                place.operating_status.clone(),
                place.confidence,
            )
        }
        Feature::Address(address) => (address_label(address), "address", None, None),
        _ => return Ok(None),
    };
    let mut document = Document {
        summary: Summary {
            id: common.id.clone(),
            name,
            kind: kind.to_owned(),
            point,
            operating_status,
            entity: Default::default(),
        },
        source_release: release_id.to_owned(),
        confidence,
        raw_address: None,
        admin_hierarchy: Vec::new(),
        precision: "point".to_owned(),
        duplicate_group: None,
        details: Default::default(),
    };
    match feature {
        Feature::Division(division) => {
            document.admin_hierarchy = ctx
                .division_hierarchies
                .get(&division.common.id)
                .cloned()
                .unwrap_or_default();
        }
        Feature::Place(place) => {
            document.raw_address = (!place.addresses.is_empty()).then(|| json!(place.addresses));
            document.admin_hierarchy = ctx.region_index.hierarchy_at(point);
        }
        Feature::Address(address) => {
            document.raw_address = Some(json!({
                "address_levels": address.address_levels,
                "postal_city": address.postal_city,
                "country": address.country,
                "number": address.number,
                "street": address.street,
                "postcode": address.postcode,
                "unit": address.unit,
            }));
            if legacy {
                document.admin_hierarchy = ctx.region_index.hierarchy_at(point);
            }
            document.precision = if address.number.is_some() {
                "house_number"
            } else {
                "address_point"
            }
            .to_owned();
        }
        _ => {}
    }
    Ok(Some(document))
}

#[cfg(test)]
fn entry_from_feature(
    feature: &Feature,
    release_id: &str,
    ctx: &GeoContext,
    indexed_dict: &IndexedTownDictionary<'_>,
) -> io::Result<Option<Entry>> {
    let Some(document) = document_from_feature(feature, release_id, ctx, true)? else {
        return Ok(None);
    };
    let score = match feature {
        Feature::Division(division) => match division.subtype.as_str() {
            "country" => 16,
            "region" | "dependency" => 13,
            "county" | "localadmin" | "locality" => 10,
            "borough" | "macrohood" => 8,
            "neighborhood" => 2,
            "microhood" => 1,
            _ => 0,
        },
        Feature::Place(place)
            if place.operating_status.as_deref() == Some("temporarily_closed") =>
        {
            -40
        }
        _ => 0,
    };
    let name = document.summary.name.clone();
    let mut entry = Entry {
        document,
        score,
        labels: BTreeMap::new(),
        inline_bonus: 0,
    };
    entry.label(&name, 20);
    match feature {
        Feature::Division(division) => {
            for alias in names(division.names.as_ref()) {
                entry.label(alias, 20);
                if let Some(parent) = entry.document.admin_hierarchy.last() {
                    let joined = normalize(&format!("{parent}{alias}"));
                    if !joined.contains(' ') {
                        entry.label(&joined, 20);
                    }
                }
            }
        }
        Feature::Place(place) => {
            entry.inline_bonus =
                (place.confidence.unwrap_or_default().clamp(0.0, 1.0) * 4.0).round() as i32;
            if place.addresses.iter().any(|address| {
                address
                    .postcode
                    .as_ref()
                    .is_some_and(|code| !code.trim().is_empty())
            }) {
                entry.inline_bonus += 2;
            }
            for alias in names(place.names.as_ref()) {
                entry.label(alias, 20);
            }
            for label in place
                .basic_category
                .iter()
                .chain(place.taxonomy.iter().flat_map(|taxonomy| {
                    std::iter::once(&taxonomy.primary)
                        .chain(&taxonomy.hierarchy)
                        .chain(&taxonomy.alternates)
                }))
            {
                entry.label(label, 4);
                entry.label(&label.replace('_', " "), 4);
            }
        }
        Feature::Address(address) => {
            address_labels_indexed(&mut entry, address, indexed_dict);
        }
        _ => {}
    }
    let hierarchy = entry.document.admin_hierarchy.clone();
    for admin in hierarchy {
        entry.label(&admin, 3);
    }
    Ok(Some(entry))
}

#[cfg(test)]
pub(crate) fn prepare(
    features: &[&Feature],
    release_id: &str,
    perspective: Option<&str>,
) -> io::Result<Prepared> {
    let ctx = build_context(features, perspective);
    let indexed_dict = IndexedTownDictionary::new(&ctx.dictionary);

    let mut ordered: Vec<_> = features.to_vec();
    ordered.sort_by(|a, b| {
        a.common()
            .id
            .cmp(&b.common().id)
            .then_with(|| a.theme().cmp(b.theme()))
    });
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    let mut duplicates = BTreeMap::<DuplicateKey, Vec<(usize, [f64; 2])>>::new();
    for feature in ordered {
        let common = feature.common();
        let Geometry::Point(point) = &common.geometry else {
            continue;
        };
        if !seen.insert((feature.theme(), common.id.as_str())) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("duplicate ID {}", common.id),
            ));
        }
        let Some(entry) = entry_from_feature(feature, release_id, &ctx, &indexed_dict)? else {
            continue;
        };
        if let Feature::Place(place) = feature {
            if let (Some(brand), Some(raw_address), Some(_)) = (
                place.brand.as_ref(),
                entry.document.raw_address.as_ref(),
                preferred_name(place.names.as_ref()),
            ) {
                let brand = brand
                    .wikidata
                    .as_deref()
                    .or(preferred_name(brand.names.as_ref()));
                if let Some(brand) = brand.filter(|_| !common.sources.is_empty()) {
                    let key = DuplicateKey {
                        name: normalize(&entry.document.summary.name),
                        brand: normalize(brand),
                        address: raw_address.to_string(),
                        sources: common.sources.iter().map(SourceKey::from).collect(),
                    };
                    duplicates
                        .entry(key)
                        .or_default()
                        .push((entries.len(), *point));
                }
            }
        }
        entries.push(entry);
    }
    for group in duplicates.values() {
        let mut representatives: Vec<(usize, [f64; 2])> = Vec::new();
        for &(index, point) in group {
            if let Some(&(root, _)) = representatives
                .iter()
                .find(|&&(_, center)| nearby(center, point))
            {
                let id = entries[root].document.summary.id.clone();
                entries[root].document.duplicate_group = Some(id.clone());
                entries[index].document.duplicate_group = Some(id);
            } else {
                representatives.push((index, point));
            }
        }
    }
    Ok(Prepared {
        entries,
        dictionary: ctx.dictionary,
        area_selections: ctx.area_selections,
    })
}

#[cfg(test)]
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct DuplicateKey {
    name: String,
    brand: String,
    address: String,
    sources: BTreeSet<SourceKey>,
}

#[cfg(test)]
#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct SourceKey(String, Option<String>, Option<String>);

#[cfg(test)]
impl From<&Source> for SourceKey {
    fn from(source: &Source) -> Self {
        Self(
            source.dataset.clone(),
            source.provider.clone(),
            source.resource.clone(),
        )
    }
}

#[cfg(test)]
fn nearby([lon, lat]: [f64; 2], [other_lon, other_lat]: [f64; 2]) -> bool {
    let delta_lon = (lon - other_lon + 180.0).rem_euclid(360.0) - 180.0;
    let x = delta_lon * lat.to_radians().cos();
    let y = lat - other_lat;
    111_200.0 * x.hypot(y) <= 15.0
}

fn names(names: Option<&Names>) -> impl Iterator<Item = &str> {
    names.into_iter().flat_map(|names| {
        names
            .primary
            .iter()
            .chain(names.common.values())
            .map(String::as_str)
    })
}

fn preferred_name(value: Option<&Names>) -> Option<&str> {
    names(value).next()
}

fn division_hierarchy(division: &Division, divisions: &BTreeMap<&str, &Division>) -> Vec<String> {
    if let Some(default) = division
        .hierarchies
        .first()
        .filter(|hierarchy| !hierarchy.is_empty())
    {
        return default
            .iter()
            .filter(|item| item.division_id != division.common.id)
            .filter_map(|item| {
                item.name.as_deref().or_else(|| {
                    preferred_name(divisions.get(item.division_id.as_str())?.names.as_ref())
                })
            })
            .map(str::to_owned)
            .collect();
    }
    let mut names = Vec::new();
    let mut visited = BTreeSet::from([division.common.id.as_str()]);
    let mut parent = division.parent_division_id.as_deref();
    while let Some(id) = parent.filter(|id| visited.insert(*id)) {
        let Some(ancestor) = divisions.get(id) else {
            break;
        };
        names.extend(preferred_name(ancestor.names.as_ref()).map(str::to_owned));
        parent = ancestor.parent_division_id.as_deref();
    }
    names.reverse();
    names
}

fn perspective_rank(perspective: Option<&Perspectives>, country: Option<&str>) -> u8 {
    let Some(perspective) = perspective else {
        return 1;
    };
    if let Some(country) = country {
        if perspective
            .disputed_by
            .iter()
            .any(|name| name.eq_ignore_ascii_case(country))
        {
            return 3;
        }
        if perspective
            .accepted_by
            .iter()
            .any(|name| name.eq_ignore_ascii_case(country))
        {
            return 0;
        }
    }
    2
}

fn contains(geometry: &Geometry, point: [f64; 2]) -> bool {
    let polygon = |rings: &[Vec<[f64; 2]>]| {
        rings.split_first().is_some_and(|(outer, holes)| {
            inside_ring(outer, point) && !holes.iter().any(|hole| inside_ring(hole, point))
        })
    };
    match geometry {
        Geometry::Polygon(rings) => polygon(rings),
        Geometry::MultiPolygon(polygons) => polygons.iter().any(|rings| polygon(rings)),
        _ => false,
    }
}

fn inside_ring(ring: &[[f64; 2]], point: [f64; 2]) -> bool {
    let Some(&[origin, _]) = ring.first() else {
        return false;
    };
    let unwrap = |lon: f64| (lon - origin + 180.0).rem_euclid(360.0) - 180.0;
    let [lon, y] = point;
    let x = unwrap(lon);
    let mut inside = false;
    for pair in ring.windows(2) {
        let [a_lon, a_y] = pair[0];
        let [b_lon, b_y] = pair[1];
        let a_x = unwrap(a_lon);
        let b_x = unwrap(b_lon);
        if x >= a_x.min(b_x)
            && x <= a_x.max(b_x)
            && y >= a_y.min(b_y)
            && y <= a_y.max(b_y)
            && ((x - a_x) * (b_y - a_y) - (y - a_y) * (b_x - a_x)).abs() < 1e-12
        {
            return true;
        }
        if (a_y > y) != (b_y > y) && x < (b_x - a_x) * (y - a_y) / (b_y - a_y) + a_x {
            inside = !inside;
        }
    }
    inside
}

fn address_label(address: &Address) -> String {
    let street = address.street.iter().map(String::as_str);
    let number = address.number.iter().map(String::as_str);
    let unit = address.unit.iter().map(String::as_str);
    let levels = address
        .address_levels
        .iter()
        .filter_map(|level| level.value.as_deref());
    let mut parts: Vec<_> = if address.country == "JP" {
        levels.chain(street).chain(number).chain(unit).collect()
    } else {
        number.chain(street).chain(unit).chain(levels).collect()
    };
    if parts.is_empty() {
        parts.extend(
            address
                .postal_city
                .as_deref()
                .or(address.postcode.as_deref()),
        );
    }
    if parts.is_empty() {
        parts.push(&address.common.id);
    }
    parts.join(" ")
}

#[cfg(test)]
fn address_labels_indexed(
    entry: &mut Entry,
    address: &Address,
    dictionary: &IndexedTownDictionary<'_>,
) {
    for label in [
        &address.street,
        &address.number,
        &address.unit,
        &address.postal_city,
        &address.postcode,
    ]
    .into_iter()
    .filter_map(Option::as_deref)
    .chain(
        address
            .address_levels
            .iter()
            .filter_map(|level| level.value.as_deref()),
    ) {
        entry.label(label, 10);
    }
    if address.country != "JP" {
        return;
    }
    if let Some(number) = address.number.as_deref().and_then(normalize_address_number) {
        entry.label(&number, 10);
    }
    let labels = [
        entry.document.summary.name.clone(),
        entry.document.summary.name.replace(' ', ""),
    ];
    for text in &labels {
        entry.label(text, 20);
        if let Some(tokens) = dictionary.analyze(text).address_tokens {
            for token in &tokens {
                entry.label(token, 10);
            }
            entry.label(&tokens.concat(), 20);
        }
    }
    if let (Some(street), Some(number)) = (&address.street, &address.number) {
        let first_part = format!("{street}{number}");
        entry.label(&first_part, 20);
        if let Some(tokens) = dictionary.analyze(&first_part).address_tokens {
            for token in &tokens {
                entry.label(token, 10);
            }
            entry.label(&tokens.concat(), 20);
        }
    }
}

struct LandRepresentative {
    point: [f64; 2],
    bbox: [f64; 4],
    area_id: String,
    method: RepresentativeMethod,
}

fn is_land(area: &DivisionArea) -> bool {
    area.is_land == Some(true) || area.class.as_deref() == Some("land")
}

type Polygon = [Vec<[f64; 2]>];

fn polygons(geometry: &Geometry) -> &[Vec<Vec<[f64; 2]>>] {
    match geometry {
        Geometry::Polygon(rings) => std::slice::from_ref(rings),
        Geometry::MultiPolygon(polygons) => polygons,
        _ => &[],
    }
}

fn ring_position(ring: &[[f64; 2]], [lon, lat]: [f64; 2]) -> Option<bool> {
    let dx = |x: f64| {
        let delta = x - lon;
        if delta.abs() <= 180.0 {
            delta
        } else {
            (delta + 180.0).rem_euclid(360.0) - 180.0
        }
    };
    let mut inside = false;
    for edge in ring.windows(2) {
        let (a, b) = (edge[0], edge[1]);
        let (x, y) = (dx(a[0]), dx(b[0]));
        // Avoid treating the opposite meridian as an edge.
        if (x - y).abs() > 180.0 {
            continue;
        }
        if x.min(y) <= 0.0
            && x.max(y) >= 0.0
            && a[1].min(b[1]) <= lat
            && a[1].max(b[1]) >= lat
            && x * (b[1] - lat) == y * (a[1] - lat)
        {
            return None;
        }
        if (a[1] > lat) != (b[1] > lat) && x + (y - x) * (lat - a[1]) / (b[1] - a[1]) > 0.0 {
            inside = !inside;
        }
    }
    Some(inside)
}

fn strictly_inside(polygon: &Polygon, point: [f64; 2]) -> bool {
    polygon.split_first().is_some_and(|(outer, holes)| {
        ring_position(outer, point) == Some(true)
            && holes
                .iter()
                .all(|ring| ring_position(ring, point) == Some(false))
    })
}

fn surface_area(polygon: &Polygon) -> f64 {
    let ring_area = |ring: &Vec<[f64; 2]>| {
        ring.windows(2)
            .map(|edge| {
                let (a, b) = (edge[0], edge[1]);
                let dx = (b[0] - a[0] + 180.0).rem_euclid(360.0) - 180.0;
                dx.to_radians() * (a[1].to_radians().sin() + b[1].to_radians().sin())
            })
            .sum::<f64>()
            .abs()
    };
    polygon.split_first().map_or(0.0, |(outer, holes)| {
        ring_area(outer) - holes.iter().map(ring_area).sum::<f64>()
    })
}

// At a latitude between consecutive vertices, sorted edge intersections delimit
// interior intervals. Use the widest interval on a scanline near the middle.
fn point_on_surface(polygon: &Polygon) -> Option<[f64; 2]> {
    let origin = polygon.first()?.first()?[0];
    let x = |lon: f64| (lon - origin + 180.0).rem_euclid(360.0) - 180.0;
    let mut levels: Vec<_> = polygon.iter().flatten().map(|p| p[1]).collect();
    levels.sort_by(f64::total_cmp);
    levels.dedup();
    let mid = (levels.len().checked_sub(1)?) / 2;
    let mut crossings = Vec::new();
    for gap in (mid..levels.len() - 1).chain((0..mid).rev()) {
        let lat = (levels[gap] + levels[gap + 1]) / 2.0;
        crossings.clear();
        for edge in polygon.iter().flat_map(|ring| ring.windows(2)) {
            let (a, b) = (edge[0], edge[1]);
            if (a[1] > lat) != (b[1] > lat) {
                crossings.push(x(a[0]) + (x(b[0]) - x(a[0])) * (lat - a[1]) / (b[1] - a[1]));
            }
        }
        crossings.sort_by(f64::total_cmp);
        if let Some(pair) = crossings
            .chunks_exact(2)
            .max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0])))
        {
            let lon = (origin + (pair[0] + pair[1]) / 2.0 + 180.0).rem_euclid(360.0) - 180.0;
            if strictly_inside(polygon, [lon, lat]) {
                return Some([lon, lat]);
            }
        }
    }
    None
}

fn land_representative(
    candidates: &[&DivisionArea],
    rank: impl Fn(&DivisionArea) -> u8,
    source: [f64; 2],
) -> Option<LandRepresentative> {
    let selected = candidates
        .iter()
        .filter(|a| is_land(a) && rank(a) < 3)
        .map(|a| rank(a))
        .min()?;
    let mut bbox = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let mut containing = None;
    let mut largest = None;
    for area in candidates
        .iter()
        .filter(|a| is_land(a) && rank(a) == selected)
    {
        let bounds = geometry_bbox(&area.common.geometry);
        bbox = [
            bbox[0].min(bounds[0]),
            bbox[1].min(bounds[1]),
            bbox[2].max(bounds[2]),
            bbox[3].max(bounds[3]),
        ];
        for polygon in polygons(&area.common.geometry) {
            if containing.is_none() && strictly_inside(polygon, source) {
                containing = Some(&area.common.id);
            }
            let size = surface_area(polygon);
            if largest.as_ref().is_none_or(|(best, _, _)| size > *best) {
                largest = Some((size, &area.common.id, polygon));
            }
        }
    }
    let (area_id, point, method) = if let Some(id) = containing {
        (id, source, RepresentativeMethod::DivisionPoint)
    } else {
        let (_, id, polygon) = largest?;
        (
            id,
            point_on_surface(polygon)?,
            RepresentativeMethod::DivisionLandSurface,
        )
    };
    Some(LandRepresentative {
        point,
        bbox,
        area_id: area_id.clone(),
        method,
    })
}

pub(crate) struct CountryMask<'a> {
    country: Option<&'a str>,
    land: Vec<CountryArea<'a>>,
    foreign_land: Vec<CountryArea<'a>>,
}

struct CountryArea<'a> {
    geometry: &'a Geometry,
    bounds: [f64; 4],
}

impl CountryArea<'_> {
    fn contains(&self, p: [f64; 2]) -> bool {
        let [w, s, e, n] = self.bounds;
        p[1] >= s
            && p[1] <= n
            && p[0] >= w
            && p[0] <= e
            && polygons(self.geometry)
                .iter()
                .any(|poly| strictly_inside(poly, p))
    }
}

impl<'a> CountryMask<'a> {
    pub(crate) fn new(
        country: Option<&'a str>,
        perspective: Option<&str>,
        divisions: &[&'a Feature],
    ) -> Self {
        let Some(code) = country else {
            return Self {
                country,
                land: Vec::new(),
                foreign_land: Vec::new(),
            };
        };
        let candidates = divisions.iter().filter_map(|feature| match feature {
            Feature::DivisionArea(area)
                if area.subtype == "country"
                    && is_land(area)
                    && perspective_rank(area.perspectives.as_ref(), perspective) < 3 =>
            {
                Some(area)
            }
            _ => None,
        });
        let mut ranks = BTreeMap::new();
        for area in candidates.clone() {
            let rank = perspective_rank(area.perspectives.as_ref(), perspective);
            ranks
                .entry(area.country.as_str())
                .and_modify(|other: &mut u8| *other = (*other).min(rank))
                .or_insert(rank);
        }
        let mut land = Vec::new();
        let mut foreign_land = Vec::new();
        for area in candidates {
            if ranks[area.country.as_str()]
                != perspective_rank(area.perspectives.as_ref(), perspective)
            {
                continue;
            }
            let shape = CountryArea {
                geometry: &area.common.geometry,
                bounds: geometry_bbox(&area.common.geometry),
            };
            if code.eq_ignore_ascii_case(&area.country) {
                land.push(shape);
            } else {
                foreign_land.push(shape);
            }
        }
        Self {
            country,
            land,
            foreign_land,
        }
    }

    pub(crate) fn position_conflicts(&self, feature: &Feature) -> bool {
        !self.foreign_land.is_empty()
            && matches!(feature, Feature::Place(_))
            && matches!(feature.common().geometry, Geometry::Point(p)
                if self.foreign_land.iter().any(|area| area.contains(p)) && !self.land.iter().any(|area| area.contains(p)))
    }

    pub(crate) fn accept(&self, feature: &Feature) -> Option<&'static str> {
        let Some(country) = self.country else {
            return Some("unfiltered");
        };
        let matches = |code: &str| code.trim().eq_ignore_ascii_case(country);
        match feature {
            Feature::Division(row) => matches(&row.country).then_some("division_country"),
            Feature::DivisionArea(row) => matches(&row.country).then_some("area_country"),
            Feature::Address(row) => matches(&row.country).then_some("address_country"),
            Feature::Place(row) => {
                let codes = row
                    .addresses
                    .iter()
                    .filter_map(|a| a.country.as_deref())
                    .map(str::trim)
                    .filter(|code| !code.is_empty());
                let domestic = codes.clone().any(matches);
                let foreign = codes.clone().any(|code| !matches(code));
                match (domestic, foreign) {
                    (true, false) => Some("place_address_country"),
                    (false, true) => None,
                    _ => {
                        let Geometry::Point(p) = row.common.geometry else {
                            return None;
                        };
                        self.land
                            .iter()
                            .any(|area| area.contains(p))
                            .then_some(if domestic {
                                "conflicting_place_countries_land"
                            } else {
                                "no_place_country_land"
                            })
                    }
                }
            }
            _ => None,
        }
    }
}

pub(crate) const CATEGORY_ALIASES: &[(&[&str], &[&str])] = &[
    (
        &["コンビニ", "コンビニエンスストア"],
        &["convenience_store"],
    ),
    (&["病院"], &["hospital"]),
    (&["カフェ", "喫茶店"], &["cafe", "coffee_shop"]),
    (&["ホテル"], &["hotel"]),
    (&["薬局"], &["pharmacy", "pharmacy_and_drug_store"]),
    (&["郵便局"], &["post_office"]),
    (
        &["スーパー", "スーパーマーケット"],
        &["supermarket", "grocery_store"],
    ),
    (&["銀行"], &["bank"]),
    (&["駅"], &["train_station"]),
    (&["空港"], &["airport"]),
    (&["公園"], &["park"]),
    (&["図書館"], &["library"]),
    (&["博物館"], &["museum"]),
    (&["レストラン"], &["restaurant"]),
    (&["ガソリンスタンド"], &["gas_station"]),
];

pub(crate) fn category_labels(slug: &str) -> impl Iterator<Item = String> + '_ {
    [slug.to_owned(), slug.replace('_', " ")].into_iter().chain(
        CATEGORY_ALIASES
            .iter()
            .filter(move |(_, slugs)| slugs.contains(&slug))
            .flat_map(|(labels, _)| labels.iter().map(|label| (*label).to_owned())),
    )
}

fn taxonomy_evidence(place: &overture_schema::Place) -> BTreeMap<String, u8> {
    let mut evidence = BTreeMap::new();
    let mut add = |slug: &String, bit: u8| {
        if !slug.is_empty() {
            *evidence.entry(slug.clone()).or_default() |= bit;
        }
    };
    if let Some(slug) = &place.basic_category {
        add(slug, 1);
    }
    if let Some(taxonomy) = &place.taxonomy {
        add(&taxonomy.primary, 2);
        for slug in &taxonomy.hierarchy {
            add(slug, 4);
        }
        for slug in &taxonomy.alternates {
            add(slug, 8);
        }
    }
    evidence
}

#[derive(Debug, Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Alias {
    pub(crate) key: String,
    pub(crate) raw: String,
    pub(crate) language: Option<String>,
    pub(crate) kind: String,
}

pub(crate) fn aliases(
    feature: &Feature,
    document: &Document,
    perspective: Option<&str>,
) -> BTreeSet<Alias> {
    let (names, division) = match feature {
        Feature::Division(d) => (d.names.as_ref(), Some(d)),
        Feature::Place(p) => (p.names.as_ref(), None),
        _ => (None, None),
    };
    let mut aliases = BTreeSet::new();
    let mut add = |raw: &str, lang: Option<&str>, kind: &str| {
        let key = reading_key(raw);
        if !key.is_empty() {
            aliases.insert(Alias {
                key,
                raw: raw.to_owned(),
                language: lang.map(str::to_owned),
                kind: kind.to_owned(),
            });
        }
    };
    add(&document.summary.name, None, "primary");
    if let Some(names) = names {
        for (lang, name) in &names.common {
            add(name, Some(lang), "common");
            if lang.eq_ignore_ascii_case("ja-Hira")
                && let Some(division) = division
                && let Some((_, suffix)) = admin_suffix(&document.summary.name, &division.subtype)
                && let Some(short) = name.strip_suffix(suffix)
                && !short.is_empty()
            {
                add(short, Some(lang), "reading_short");
            }
        }
        for rule in &names.rules {
            if rule.side.is_none()
                && rule.between.is_none()
                && (rule.perspectives.is_none()
                    || perspective_rank(rule.perspectives.as_ref(), perspective) == 0)
            {
                let kind = match (&rule.perspectives, perspective) {
                    (Some(_), Some(country)) => {
                        format!("{}@{}", rule.variant, country.to_ascii_uppercase())
                    }
                    _ => rule.variant.clone(),
                };
                add(&rule.value, rule.language.as_deref(), &kind);
            }
        }
    }
    if document.details.categories.contains_key("train_station") {
        let normalized = geo_text_norm::normalize(&document.summary.name);
        if let Some(station) = station_core(&normalized)
            && station != normalized
        {
            add(station, Some("ja"), "station");
        }
    }
    if let Some(division) = division {
        let primary = &document.summary.name;
        if let Some((suffix, _)) = admin_suffix(primary, &division.subtype)
            && let Some(short) = primary.strip_suffix(suffix)
            && !short.is_empty()
        {
            add(short, Some("ja"), "admin_short");
        }
        let parents = &document.admin_hierarchy;
        for start in 0..parents.len() {
            add(
                &format!("{}{primary}", parents[start..].concat()),
                None,
                "qualified",
            );
        }
    }
    aliases
}

pub(crate) fn station_core(name: &str) -> Option<&str> {
    let end = name.find('駅')? + '駅'.len_utf8();
    let label = &name[..end];
    let label = label.rsplit([' ', '・', '/']).next()?;
    let label = label
        .rsplit_once('線')
        .map_or(label, |(_, station)| station);
    let label = ["jr東日本", "jr西日本", "jr", "東京メトロ"]
        .into_iter()
        .find_map(|operator| label.strip_prefix(operator))
        .unwrap_or(label);
    (label != "駅" && !label.is_empty()).then_some(label)
}

fn admin_suffix(name: &str, subtype: &str) -> Option<(char, &'static str)> {
    let suffix = name.chars().last()?;
    let reading = match (subtype, suffix) {
        ("region", '都') => "と",
        ("region", '府') => "ふ",
        ("region", '県') => "けん",
        ("region", '道') => "どう",
        ("locality" | "localadmin", '市') => "し",
        ("locality" | "localadmin" | "borough" | "macrohood", '区') => "く",
        ("county", '郡') => "ぐん",
        ("locality" | "localadmin", '町') => "ちょう",
        ("locality" | "localadmin", '村') => "むら",
        _ => return None,
    };
    Some((suffix, reading))
}

pub(crate) fn address_identity(address: &Address) -> Option<(String, String)> {
    let street = address
        .street
        .as_deref()
        .filter(|street| !street.trim().is_empty())?;
    let levels = address
        .address_levels
        .iter()
        .map(|level| geo_core::compact_address_key(level.value.as_deref().unwrap_or("")))
        .collect::<Vec<_>>();
    let area =
        key(std::iter::once(address.country.as_str()).chain(levels.iter().map(String::as_str)));
    let street = key([area.as_str(), &geo_core::compact_address_key(street)]);
    Some((area, street))
}

pub(crate) fn address_centers(address: &Address) -> Vec<(String, String)> {
    let Some((area, street)) = address_identity(address) else {
        return Vec::new();
    };
    let name = address.street.as_ref().unwrap();
    let mut centers = vec![(street, name.clone())];
    if let Some(town) = geo_core::chome_stem(name) {
        let town_key = geo_core::compact_address_key(town);
        centers.push((
            format!("town/{area}/{}", key([town_key.as_str()])),
            town.to_owned(),
        ));
    }
    centers
}

pub(crate) fn enrich_document(
    feature: &Feature,
    ctx: &GeoContext,
    doc: &mut Document,
    evidence: &str,
) {
    use RepresentativeMethod::*;
    doc.details.country_evidence = Some(evidence.to_owned());
    doc.details.source_datasets = feature
        .common()
        .sources
        .iter()
        .map(|source| source.dataset.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    match feature {
        Feature::Division(d) => {
            doc.details.source_point = Some(doc.summary.point);
            doc.details.subtype = Some(d.subtype.clone());
            doc.summary.entity.subtype = Some(d.subtype.clone());
            let method = if let Some(rep) = ctx.land.get(&d.common.id) {
                doc.summary.point = rep.point;
                doc.details.land_bbox = Some(rep.bbox);
                doc.details.bbox = Some(rep.bbox);
                doc.details.area_id = Some(rep.area_id.clone());
                rep.method
            } else {
                DivisionPointNoLand
            };
            doc.details.representative_method = Some(method);
            doc.summary.entity.representative_method = Some(method);
            doc.details.parent_ids = ctx
                .parent_ids
                .get(&d.common.id)
                .cloned()
                .unwrap_or_default();
        }
        Feature::Place(p) => {
            doc.details.categories = taxonomy_evidence(p);
            doc.summary.entity.category = p
                .taxonomy
                .as_ref()
                .map(|t| t.primary.clone())
                .or_else(|| p.basic_category.clone());
        }
        Feature::Address(address) => {
            doc.admin_hierarchy = address
                .address_levels
                .iter()
                .filter_map(|l| l.value.clone())
                .collect();
            let region = geo_core::compact_address_key(&doc.admin_hierarchy.concat());
            if let Some(Some(id)) = ctx.municipalities.get(&region) {
                doc.details.parent_ids = ctx.parent_ids.get(id).cloned().unwrap_or_default();
                doc.details.parent_ids.push(id.clone());
            }
            if let Some((area, street)) = address_identity(address) {
                doc.details.area_id = Some(area);
                doc.details.street_id = Some(street);
            }
        }
        _ => {}
    }
    doc.summary.entity.parent_label = doc.admin_hierarchy.last().cloned();
}
