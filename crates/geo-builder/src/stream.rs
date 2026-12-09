use crate::{
    BuildOptions, Error, Manifest, Profile, Section, SectionKind, archive, index, records,
};
use overture_schema::{Attribution, Feature, parse_fixtures};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const RUN_BYTES: usize = 256 * 1024 * 1024;
const FAN_IN: usize = 64;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Both builders pass their input through the same admission and indexing steps.
pub fn build_streaming(
    output: impl AsRef<Path>,
    division_files: &[impl AsRef<Path>],
    data_files: &[impl AsRef<Path>],
    release_id: &str,
    options: BuildOptions,
) -> Result<Attribution, Error> {
    let mut divisions = Vec::new();
    for path in division_files {
        stream_jsonl_features(path.as_ref(), |feature| {
            if matches!(feature, Feature::Division(_) | Feature::DivisionArea(_)) {
                divisions.push(feature);
            }
            Ok(())
        })?;
    }
    let divisions: Vec<_> = divisions.iter().collect();
    build_archive(output.as_ref(), &divisions, release_id, options, |ingest| {
        for path in data_files {
            stream_jsonl_features(path.as_ref(), |feature| ingest(&feature))?;
        }
        Ok(())
    })
}

pub(crate) fn build_archive(
    output: &Path,
    divisions: &[&Feature],
    release: &str,
    mut options: BuildOptions,
    read: impl FnOnce(&mut dyn FnMut(&Feature) -> io::Result<()>) -> io::Result<()>,
) -> io::Result<Attribution> {
    if release.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "OGX release ID is empty",
        ));
    }
    if let Some(country) = &mut options.country_filter {
        if country.len() != 2 || !country.bytes().all(|byte| byte.is_ascii_alphabetic()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a two-letter country code",
            ));
        }
        country.make_ascii_uppercase();
    }
    let workspace = Workspace::new(output)?;
    let mask = records::CountryMask::new(
        options.country_filter.as_deref(),
        options.perspective_country.as_deref(),
        divisions,
    );
    let section_kinds: &[_] = match options.profile {
        Profile::Unified => &[SectionKind::Unified],
        Profile::Isolated => &[SectionKind::NonOdbl, SectionKind::Odbl],
    };
    let position = |feature: &Feature| {
        usize::from(options.profile == Profile::Isolated && crate::is_odbl(feature))
    };
    let mut inputs: Vec<Runs<(Feature, String)>> = section_kinds
        .iter()
        .map(|_| Runs::defaults(&workspace))
        .collect();
    let mut attributions: Vec<_> = section_kinds
        .iter()
        .map(|_| AttributionRows::default())
        .collect();
    let mut admitted = BTreeMap::<_, u64>::new();
    let mut country_conflicts = 0_u64;
    let mut street_centers = vec![BTreeMap::<String, Center>::new(); section_kinds.len()];
    let mut name_support = vec![BTreeMap::<(String, i32, i32), u32>::new(); section_kinds.len()];
    let mut ingest = |feature: &Feature| -> io::Result<()> {
        let evidence = mask.accept(feature);
        *admitted
            .entry((feature.theme(), evidence.unwrap_or("excluded")))
            .or_default() += 1;
        let Some(evidence) = evidence else {
            return Ok(());
        };
        if evidence == "place_address_country" && mask.position_conflicts(feature) {
            country_conflicts += 1;
        }
        let section = position(feature);
        attributions[section].add(release, feature);
        if let Feature::DivisionArea(_) = feature {
            return Ok(());
        }
        if let Feature::Address(address) = feature
            && let overture_schema::Geometry::Point(point) = address.common.geometry
        {
            for (group, _) in records::address_centers(address) {
                street_centers[section].entry(group).or_default().add(point);
            }
        }
        if let Feature::Place(place) = feature
            && place.operating_status.as_deref() != Some("permanently_closed")
            && let Some(key) = index::support_cell(place)
        {
            *name_support[section].entry(key).or_default() += 1;
        }
        inputs[section].push(
            format!("{}\0{}", feature.common().id, feature.theme()),
            &(feature, evidence),
        )
    };
    let selected: Vec<_> = divisions
        .iter()
        .copied()
        .filter(|feature| mask.accept(feature).is_some())
        .collect();
    for feature in divisions {
        ingest(feature)?;
    }
    read(&mut ingest)?;
    eprintln!("OGX country admission: {admitted:?}");
    eprintln!("OGX explicit country conflicts with foreign land: {country_conflicts}");
    let attribution = AttributionRows::combine(release, &attributions);
    archive::write(output, |writer| {
        let mut sections = Vec::new();
        for (n, &kind) in section_kinds.iter().enumerate() {
            let divisions: Vec<_> = selected
                .iter()
                .copied()
                .filter(|f| position(f) == n)
                .collect();
            let context =
                records::build_context(&divisions, options.perspective_country.as_deref());
            let start = writer.offset;
            let raw_start = writer.expanded_bytes;
            let mut document_stats = BTreeMap::<&str, (u64, u64)>::new();
            let mut indices = index::V3IndexWriter::new(&workspace);
            let mut previous = None;
            for row in inputs[n].finish()? {
                let (key, (feature, evidence)) = row?;
                if previous.as_ref() == Some(&key) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("duplicate feature {}", feature.common().id),
                    ));
                }
                previous = Some(key);
                let Some(mut document) =
                    records::document_from_feature(&feature, release, &context, false)?
                else {
                    continue;
                };
                let before = writer.offset;
                records::enrich_document(&feature, &context, &mut document, &evidence);
                let centers = if let Feature::Address(address) = &feature {
                    records::address_centers(address)
                        .into_iter()
                        .filter_map(|(group, label)| {
                            let center = street_centers[n].get(&group)?.point();
                            Some((group, label, center))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let support = if let Feature::Place(place) = &feature {
                    index::spatial_support(place, &name_support[n])
                } else {
                    0
                };
                indices.document(
                    writer,
                    &feature,
                    &document,
                    centers,
                    support,
                    context.perspective.as_deref(),
                )?;
                let stats = document_stats.entry(feature.theme()).or_default();
                stats.0 += 1;
                stats.1 += writer.offset - before;
            }
            eprintln!("OGX documents per theme (rows, compressed bytes): {document_stats:?}");
            eprintln!(
                "OGX documents: {} compressed bytes, {} expanded bytes, {} sorted runs",
                writer.offset - start,
                writer.expanded_bytes - raw_start,
                inputs[n].run_count()
            );
            inputs[n].clear()?;
            street_centers[n].clear();
            name_support[n].clear();
            let index = indices.finish(writer)?;
            sections.push(Section {
                kind,
                attribution: AttributionRows::combine(release, &attributions[n..=n]),
                index,
                offsets: [start, writer.offset],
                selected_areas: context.area_selections,
            });
        }
        Ok(Manifest {
            format_version: archive::FORMAT_VERSION,
            profile: options.profile,
            release_id: release.to_owned(),
            perspective_country: options.perspective_country,
            country_filter: options.country_filter,
            normalizer_version: Some(geo_core::V3_NORMALIZER_VERSION),
            taxonomy_version: Some(release.to_owned()),
            sections,
        })
    })?;
    Ok(attribution)
}

#[derive(Clone, Default)]
struct Center {
    sum: [i128; 2],
    count: u64,
}

impl Center {
    fn add(&mut self, point: [f64; 2]) {
        for (sum, coord) in self.sum.iter_mut().zip(point) {
            *sum += (coord * 1e7).round() as i128;
        }
        self.count += 1;
    }

    fn point(&self) -> [f64; 2] {
        self.sum.map(|value| value as f64 / self.count as f64 / 1e7)
    }
}

#[derive(Default)]
struct AttributionRows {
    sources: BTreeSet<overture_schema::AttributedSource>,
    themes: BTreeMap<String, String>,
}

impl AttributionRows {
    fn add(&mut self, release: &str, feature: &Feature) {
        let row = Attribution::collect(release, [feature]);
        self.sources.extend(row.sources);
        self.themes.extend(row.theme_licenses);
    }

    fn combine(release: &str, rows: &[Self]) -> Attribution {
        let mut result = Attribution::collect(release, []);
        result.sources = rows
            .iter()
            .flat_map(|row| row.sources.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        for row in rows {
            result.theme_licenses.extend(row.themes.clone());
        }
        result
    }
}

fn stream_jsonl_features(
    path: &Path,
    mut on_feature: impl FnMut(Feature) -> io::Result<()>,
) -> io::Result<()> {
    let reader = BufReader::with_capacity(1024 * 1024, File::open(path)?);
    for (line_no, line) in reader.lines().enumerate() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        for feature in parse_fixtures(trimmed).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}:{}: {err}", path.display(), line_no + 1),
            )
        })? {
            on_feature(feature)?;
        }
    }
    Ok(())
}

pub(crate) struct Workspace {
    dir: PathBuf,
    next: std::cell::Cell<u64>,
}

impl Workspace {
    pub(crate) fn new(output: &Path) -> io::Result<Self> {
        let dir = output.with_file_name(format!(
            ".ogx-sort-{}-{}",
            std::process::id(),
            TEMP_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir)?;
        Ok(Self {
            dir,
            next: std::cell::Cell::new(0),
        })
    }

    fn allocate(&self) -> PathBuf {
        let next = self.next.get();
        self.next.set(next + 1);
        self.dir.join(next.to_string())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub(crate) struct Runs<'a, T> {
    workspace: &'a Workspace,
    rows: Vec<(String, Vec<u8>)>,
    runs: Vec<PathBuf>,
    bytes: usize,
    limit: usize,
    marker: std::marker::PhantomData<T>,
}

impl<'a, T: DeserializeOwned> Runs<'a, T> {
    pub(crate) fn new(workspace: &'a Workspace, limit: usize) -> Self {
        Self {
            workspace,
            rows: Vec::new(),
            runs: Vec::new(),
            bytes: 0,
            limit,
            marker: std::marker::PhantomData,
        }
    }

    fn defaults(workspace: &'a Workspace) -> Self {
        Self::new(workspace, RUN_BYTES)
    }

    pub(crate) fn run_count(&self) -> usize {
        self.runs.len()
    }

    pub(crate) fn workspace(&self) -> &'a Workspace {
        self.workspace
    }

    pub(crate) fn push(&mut self, key: String, row: &impl Serialize) -> io::Result<()> {
        let encoded = serde_json::to_vec(&(key.as_str(), row)).map_err(io::Error::other)?;
        self.bytes +=
            key.capacity() + encoded.capacity() + std::mem::size_of::<(String, Vec<u8>)>();
        self.rows.push((key, encoded));
        if self.bytes >= self.limit {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.rows.is_empty() {
            return Ok(());
        }
        self.rows
            .sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let file = self.workspace.allocate();
        let mut writer = BufWriter::new(File::create(&file)?);
        for (_, bytes) in self.rows.drain(..) {
            writer.write_all(&bytes)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        self.bytes = 0;
        self.runs.push(file);
        Ok(())
    }

    pub(crate) fn finish(&mut self) -> io::Result<Merge<T>> {
        self.flush()?;
        self.rows.shrink_to_fit();
        while self.runs.len() > FAN_IN {
            let mut next = Vec::new();
            for paths in self.runs.chunks(FAN_IN) {
                let file = self.workspace.allocate();
                let mut writer = BufWriter::new(File::create(&file)?);
                let mut merge = Merge::<T>::new(paths)?;
                while let Some((_, bytes)) = merge.raw()? {
                    writer.write_all(&bytes)?;
                }
                writer.flush()?;
                drop(merge);
                for path in paths {
                    fs::remove_file(path)?;
                }
                next.push(file);
            }
            self.runs = next;
        }
        Merge::new(&self.runs)
    }

    pub(crate) fn clear(&mut self) -> io::Result<()> {
        for path in self.runs.drain(..) {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

type RunHead = Reverse<(String, Vec<u8>, usize)>;

pub(crate) struct Merge<T> {
    readers: Vec<BufReader<File>>,
    heads: BinaryHeap<RunHead>,
    marker: std::marker::PhantomData<T>,
}

impl<T> Merge<T> {
    fn new(paths: &[PathBuf]) -> io::Result<Self> {
        let mut readers = Vec::new();
        for path in paths {
            readers.push(BufReader::new(File::open(path)?));
        }
        let mut merge = Self {
            readers,
            heads: BinaryHeap::new(),
            marker: std::marker::PhantomData,
        };
        for i in 0..paths.len() {
            merge.advance(i)?;
        }
        Ok(merge)
    }

    fn advance(&mut self, i: usize) -> io::Result<()> {
        let mut line = Vec::new();
        if self.readers[i].read_until(b'\n', &mut line)? != 0 {
            // Scan the first JSON string, honoring escaped quotes in keys.
            let end = (2..line.len())
                .find(|&i| {
                    line[i] == b'"'
                        && line[..i].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 0
                })
                .ok_or_else(|| io::Error::other("invalid temporary OGX sort row"))?;
            let key: String = serde_json::from_slice(&line[1..=end]).map_err(io::Error::other)?;
            self.heads.push(Reverse((key, line, i)));
        }
        Ok(())
    }

    pub(crate) fn raw(&mut self) -> io::Result<Option<(String, Vec<u8>)>> {
        let Some(Reverse((key, line, index))) = self.heads.pop() else {
            return Ok(None);
        };
        self.advance(index)?;
        Ok(Some((key, line)))
    }
}

impl<T: DeserializeOwned> Iterator for Merge<T> {
    type Item = io::Result<(String, T)>;

    fn next(&mut self) -> Option<Self::Item> {
        self.raw().transpose().map(|row| {
            row.and_then(|(_, line)| serde_json::from_slice(&line).map_err(io::Error::other))
        })
    }
}
