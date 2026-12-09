mod contract;
mod topology;

use overture_schema::{
    Attribution, Feature, Geometry, ProhibitedTransition, parse_fixtures, valid_coord,
};
use route_core::backbone::{
    ArcDetail, BLOCK_SIZE, Backbone, GeometryWriter, SHAPE_MASK, encode_header,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};
use transport_ir::{Node, Transport};

pub fn build_backbone(
    inputs: &[PathBuf],
    release_id: &str,
    output: &Path,
) -> Result<(), Box<dyn Error>> {
    let (transport, attribution) = read_transport(inputs, release_id)?;
    let (mut graph, chains) = topology::build(&transport);
    eprintln!(
        "Backbone: {} nodes, {} base arcs",
        graph.points.len(),
        graph.arcs.len()
    );
    contract::build(&mut graph);
    eprintln!("Backbone: {} arcs including shortcuts", graph.arcs.len());
    let parent = output
        .parent()
        .ok_or("route backbone output must be a file")?;
    let name = output
        .file_name()
        .ok_or("route backbone output must be a file")?
        .to_string_lossy();
    let (mut spool, spool_file) = Temporary::new(parent, &format!("{name}.blocks"))?;
    let mut raw = Vec::with_capacity(BLOCK_SIZE);
    let mut shape_offsets = vec![0];
    let mut shape_remap = vec![0; chains.len()];
    let mut blocks = Vec::new();
    let mut offset = 0u32;
    let mut spool_writer = BufWriter::new(spool_file);
    for chain in topology::spatial_order(&chains, &transport) {
        let mut record = GeometryWriter::default();
        for group in chains[chain].edges.chunk_by(|left, right| {
            transport.edges[left.edge].original == transport.edges[right.edge].original
                && left.direction == right.direction
        }) {
            let first = group[0];
            let last = *group.last().unwrap();
            let a = &transport.edges[first.edge];
            let b = &transport.edges[last.edge];
            let (from, _) = topology::fractions(a, first.direction);
            let (_, to) = topology::fractions(b, last.direction);
            let name = a
                .attributes
                .names
                .as_ref()
                .and_then(|names| names.primary.as_deref())
                .unwrap_or("");
            let mut points = Vec::new();
            for &step in group {
                let (start, end) = topology::fractions(&transport.edges[step.edge], step.direction);
                let part = transport.edge_shape(step, start, end);
                let skip = usize::from(!points.is_empty() && points.last() == part.first());
                points.extend(part.into_iter().skip(skip));
            }
            record.push(&transport.gers_interval(first, from, to), name, &points);
        }
        let record = record.finish();
        let len = u32::try_from(record.len())?;
        shape_remap[chain] = (shape_offsets.len() - 1) as u32;
        offset = offset
            .checked_add(len)
            .ok_or("route geometry exceeds 4 GiB uncompressed")?;
        shape_offsets.push(offset);
        let mut rest = record.as_slice();
        while !rest.is_empty() {
            let size = (BLOCK_SIZE - raw.len()).min(rest.len());
            raw.extend_from_slice(&rest[..size]);
            rest = &rest[size..];
            if raw.len() == BLOCK_SIZE {
                write_block(&mut spool_writer, &mut blocks, &mut raw)?;
            }
        }
    }
    if !raw.is_empty() {
        write_block(&mut spool_writer, &mut blocks, &mut raw)?;
    }
    spool_writer.flush()?;
    drop(spool_writer);
    for arc in &mut graph.arcs {
        if let ArcDetail::Base { shape, .. } = &mut arc.detail {
            *shape = (*shape & !SHAPE_MASK) | shape_remap[(*shape & SHAPE_MASK) as usize];
        }
    }
    let header = encode_header(
        &graph.points,
        &graph.arcs,
        &graph.ports,
        &shape_offsets,
        &blocks,
        graph.distance_scale,
        release_id,
    )?;
    let header_size = header.len();
    let archive = Backbone::open(header)?;
    archive.validate()?;
    let (mut staged, mut file) = Temporary::new(parent, &name)?;
    archive.write_header(&mut file)?;
    std::io::copy(&mut File::open(&spool.path)?, &mut file)?;
    file.sync_all()?;
    let attribution_name = format!("{name}.attribution.json");
    let (mut sidecar, mut sidecar_file) = Temporary::new(parent, &attribution_name)?;
    serde_json::to_writer_pretty(&mut sidecar_file, &attribution)?;
    writeln!(sidecar_file)?;
    sidecar_file.sync_all()?;
    fs::rename(&sidecar.path, parent.join(attribution_name))?;
    sidecar.renamed = true;
    fs::rename(&staged.path, output)?;
    staged.renamed = true;
    spool.cleanup()?;
    eprintln!(
        "Backbone: {header_size} header bytes, {} blocks, {} total bytes",
        blocks.len(),
        file.metadata()?.len()
    );
    Ok(())
}

fn write_block(
    writer: &mut impl Write,
    lengths: &mut Vec<u32>,
    raw: &mut Vec<u8>,
) -> std::io::Result<()> {
    let compressed = lz4_flex::compress_prepend_size(raw);
    writer.write_all(&compressed)?;
    lengths.push(compressed.len() as u32);
    raw.clear();
    Ok(())
}

struct Temporary {
    path: PathBuf,
    renamed: bool,
}

impl Temporary {
    fn new(directory: &Path, name: &str) -> std::io::Result<(Self, File)> {
        let path = directory.join(format!(".{name}.{}.part", std::process::id()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok((
            Self {
                path,
                renamed: false,
            },
            file,
        ))
    }
    fn cleanup(&mut self) -> std::io::Result<()> {
        fs::remove_file(&self.path)?;
        self.renamed = true;
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.renamed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn read_features(
    inputs: &[PathBuf],
    mut consume: impl FnMut(Feature) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    for path in inputs {
        let reader = BufReader::new(File::open(path)?);
        for (index, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let features = parse_fixtures(&line)
                .map_err(|error| format!("{}:{}: {error}", path.display(), index + 1))?;
            for feature in features {
                consume(feature)?;
            }
        }
    }
    Ok(())
}

fn read_transport(
    inputs: &[PathBuf],
    release_id: &str,
) -> Result<(Transport, Attribution), Box<dyn Error>> {
    let mut sources = BTreeSet::new();
    let mut attribution = Attribution::collect(release_id, []);
    // Many connectors share the same source. Keep one group index per node
    // until the accepted segments tell us which connectors were used.
    let mut source_groups = BTreeMap::new();
    let mut connector_groups = Vec::new();
    let mut transport = Transport {
        release_id: release_id.into(),
        nodes: Vec::new(),
        edges: Vec::new(),
        originals: Vec::new(),
        restrictions: Vec::new(),
    };
    let mut index = BTreeMap::new();
    read_features(inputs, |feature| {
        if let Feature::Connector(connector) = &feature {
            let row = Attribution::collect(release_id, [&feature]);
            let next_group = source_groups.len();
            connector_groups.push(*source_groups.entry(row.sources).or_insert(next_group));
            let id = connector.common.id.clone();
            let Geometry::Point(point) = connector.common.geometry else {
                return Err("expected a connector point".into());
            };
            if !valid_coord(point) || index.insert(id.clone(), transport.nodes.len()).is_some() {
                return Err(format!("invalid or duplicate connector {id}").into());
            }
            transport.nodes.push(Node {
                point,
                connector_id: Some(id),
            });
        }
        Ok(())
    })?;
    let index: BTreeMap<_, _> = index
        .iter()
        .map(|(key, &value)| (key.as_str(), value))
        .collect();
    let mut rules = Vec::<(String, Vec<ProhibitedTransition>)>::new();
    let mut ids = BTreeSet::new();
    let mut excluded_roads = 0;
    let mut used_groups = vec![false; source_groups.len()];
    read_features(inputs, |feature| {
        let Feature::Segment(segment) = &feature else {
            return Ok(());
        };
        if segment.subtype != "road"
            || !matches!(
                segment.class.as_str(),
                "motorway" | "trunk" | "primary" | "secondary"
            )
        {
            return Ok(());
        }
        if !ids.insert(segment.common.id.clone()) {
            return Err(format!("duplicate road {}", segment.common.id).into());
        }
        let snapshot = [
            transport.nodes.len(),
            transport.edges.len(),
            transport.originals.len(),
        ];
        if let Err(error) = transport.split(segment, &index) {
            transport.nodes.truncate(snapshot[0]);
            transport.edges.truncate(snapshot[1]);
            transport.originals.truncate(snapshot[2]);
            excluded_roads += 1;
            eprintln!("Excluded invalid backbone road: {error}");
        } else {
            let row = Attribution::collect(release_id, [&feature]);
            sources.extend(row.sources);
            attribution.theme_licenses.extend(row.theme_licenses);
            for connector in &segment.connectors {
                let node = index[connector.connector_id.as_str()];
                used_groups[connector_groups[node]] = true;
            }
            if !segment.prohibited_transitions.is_empty() {
                rules.push((
                    segment.common.id.clone(),
                    segment.prohibited_transitions.clone(),
                ));
            }
        }
        Ok(())
    })?;
    for (group, id) in source_groups {
        if used_groups[id] {
            sources.extend(group);
        }
    }
    drop(ids);
    drop(index);
    let resolver = transport.turn_rule_resolver()?;
    let context = transport_ir::TravelContext::new(transport_ir::Mode::Car);
    let mut restrictions = Vec::new();
    let mut invalid_rules = 0;
    for (id, rules) in rules {
        for rule in rules {
            if transport_ir::matches_condition(
                &rule.when,
                &context,
                rule.when
                    .heading
                    .unwrap_or(transport_ir::Direction::Forward),
            ) != Some(true)
            {
                continue;
            }
            match resolver.resolve(&id, &rule) {
                Ok(Some(resolved)) => restrictions.extend(resolved),
                Ok(None) => {} // The rule leaves the backbone.
                Err(error) => {
                    invalid_rules += 1;
                    eprintln!("Excluded turn rule without a connected edge sequence: {error}");
                }
            }
        }
    }
    transport.restrictions = restrictions;
    eprintln!(
        "Backbone: {} roads, {excluded_roads} invalid roads, {} static car turn restrictions, {invalid_rules} invalid rules",
        transport.originals.len(),
        transport.restrictions.len()
    );
    attribution.sources = sources.into_iter().collect();
    Ok((transport, attribution))
}

#[cfg(test)]
mod tests {
    use super::*;
    use route_core::Metric;
    use std::io::{Read, Seek, SeekFrom};

    #[test]
    fn both_backbone_metrics_apply_turn_rules_and_one_way_roads() {
        let source = r#"{"type":"connector","id":"a","geometry":{"type":"Point","coordinates":[139.0,35.0]}}
{"type":"connector","id":"b","geometry":{"type":"Point","coordinates":[139.01,35.0]}}
{"type":"connector","id":"c","geometry":{"type":"Point","coordinates":[139.02,35.0]}}
{"type":"connector","id":"d","geometry":{"type":"Point","coordinates":[139.01,35.01]}}
{"type":"segment","id":"ab","subtype":"road","class":"primary","connectors":[{"connector_id":"a","at":0},{"connector_id":"b","at":1}],"access_restrictions":[{"access_type":"denied","when":{"heading":"backward"}}],"prohibited_transitions":[{"sequence":[{"connector_id":"b","segment_id":"bc"}],"final_heading":"forward"}],"geometry":{"type":"LineString","coordinates":[[139.0,35.0],[139.01,35.0]]}}
{"type":"segment","id":"bc","subtype":"road","class":"primary","connectors":[{"connector_id":"b","at":0},{"connector_id":"c","at":1}],"geometry":{"type":"LineString","coordinates":[[139.01,35.0],[139.02,35.0]]}}
{"type":"segment","id":"bd","subtype":"road","class":"primary","connectors":[{"connector_id":"b","at":0},{"connector_id":"d","at":1}],"geometry":{"type":"LineString","coordinates":[[139.01,35.0],[139.01,35.01]]}}
{"type":"segment","id":"dc","subtype":"road","class":"primary","connectors":[{"connector_id":"d","at":0},{"connector_id":"c","at":1}],"geometry":{"type":"LineString","coordinates":[[139.01,35.01],[139.02,35.0]]}}
"#;
        let directory = std::env::temp_dir();
        let (input, mut writer) = Temporary::new(&directory, "backbone-fixture.jsonl").unwrap();
        writer.write_all(source.as_bytes()).unwrap();
        drop(writer);
        let (output, writer) = Temporary::new(&directory, "backbone-fixture.org").unwrap();
        drop(writer);
        build_backbone(&[input.path.clone()], "fixture", &output.path).unwrap();
        fs::remove_file(format!("{}.attribution.json", output.path.display())).unwrap();
        let mut file = File::open(&output.path).unwrap();
        let mut header = vec![0; route_core::backbone::PREFIX_LEN];
        file.read_exact(&mut header).unwrap();
        let prefix_len = header.len();
        header.resize(Backbone::header_len(&header).unwrap(), 0);
        file.read_exact(&mut header[prefix_len..]).unwrap();
        let archive = Backbone::open(header).unwrap();
        let a = archive.connector("a").unwrap();
        let c = archive.connector("c").unwrap();
        for metric in [Metric::Fastest, Metric::Shortest] {
            assert!(
                archive
                    .search(&[(c, 0.)], &[(a, 0.)], metric)
                    .unwrap()
                    .is_none()
            );
            let path = archive
                .search(&[(a, 0.)], &[(c, 0.)], metric)
                .unwrap()
                .unwrap();
            let mut geometry = archive.geometry(path).unwrap();
            for block in geometry.ranges() {
                let mut bytes = vec![0; block.length as usize];
                file.seek(SeekFrom::Start(block.offset)).unwrap();
                file.read_exact(&mut bytes).unwrap();
                geometry.supply(block.index, &bytes).unwrap();
            }
            let result = geometry.finish().unwrap();
            let ids: Vec<_> = result
                .intervals
                .iter()
                .map(|part| part.gers_id.as_str())
                .collect();
            assert_eq!(ids, ["ab", "bd", "dc"]);
        }
    }
}
