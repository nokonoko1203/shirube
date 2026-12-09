#[cfg(any(target_arch = "wasm32", test))]
#[path = "archive_stream.rs"]
mod archive_stream;
use crate::MatchGraph;
use crate::graph::{Automaton, DfaState, SpatialNode};
use overture_schema::valid_coord;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, ErrorKind},
};
use transport_ir::{Direction, EdgeId, Transport};

const MAGIC_V1: &[u8; 8] = b"SHROMG\x01\0";
const MAGIC_V2: &[u8; 8] = b"SHROMG\x02\0";
const HEADER_LEN: usize = 56;
const ABSENT: u64 = u64::MAX;
const MAX_DECOMPRESSED_TRANSPORT_BYTES: usize = 128 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    release_id: String,
    extract_bounds: Option<[f64; 4]>,
}

impl MatchGraph {
    /// Header offsets delimit metadata, CSR adjacency, DFA tables, packed
    /// spatial tree, and variable-length original geometry and access rules.
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        self.validate_bounds()?;
        let metadata = serde_json::to_vec(&Metadata {
            release_id: self.release_id().to_owned(),
            extract_bounds: self.bounds,
        })?;
        let mut csr = Vec::new();
        put(&mut csr, self.offsets.len() as u64);
        for &offset in &self.offsets {
            put(&mut csr, offset as u64);
        }
        for &edge in &self.adjacent {
            put_edge(&mut csr, edge);
        }

        let mut dfa = Vec::new();
        put(&mut dfa, self.automaton.states.len() as u64);
        let mut total_arcs = 0;
        let mut total_matches = 0;
        for state in &self.automaton.states {
            put(&mut dfa, state.fail as u64);
            put(&mut dfa, total_arcs);
            put(&mut dfa, total_matches);
            total_arcs += state.next.len() as u64;
            total_matches += state.matched.len() as u64;
        }
        put(&mut dfa, total_arcs);
        put(&mut dfa, total_matches);
        for state in &self.automaton.states {
            for (&edge, &next) in &state.next {
                put_edge(&mut dfa, edge);
                put(&mut dfa, next as u64);
            }
        }
        for state in &self.automaton.states {
            for &matched in &state.matched {
                put(&mut dfa, matched as u64);
            }
        }

        let mut spatial = Vec::new();
        for node in &self.spatial {
            for value in node.bounds {
                put(&mut spatial, value.to_bits());
            }
            let children = node
                .children
                .map_or([ABSENT; 2], |indices| indices.map(|i| i as u64));
            put(&mut spatial, children[0]);
            put(&mut spatial, children[1]);
            put(&mut spatial, node.edge as u64);
        }

        let transport_json = serde_json::to_vec(&self.transport)?;
        let transport_compressed = lz4_flex::block::compress_prepend_size(&transport_json);
        let sections = [metadata, csr, dfa, spatial, transport_compressed];
        let mut offset = HEADER_LEN as u64;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC_V2);
        put(&mut bytes, offset);
        for section in &sections {
            offset += section.len() as u64;
            put(&mut bytes, offset);
        }
        for section in sections {
            bytes.extend(section);
        }
        Ok(bytes)
    }

    /// Read the validated transport from an OMG v2 without restoring the search tables.
    pub fn decode_transport(bytes: &[u8]) -> io::Result<Transport> {
        if !bytes.starts_with(MAGIC_V2) {
            return Err(invalid("expected OMG v2 format"));
        }
        let (_, _, transport) = read_archive(bytes)?;
        Ok(transport)
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let (metadata, offsets, transport) = read_archive(bytes)?;
        Self::decode_tables(bytes, offsets, metadata, transport)
    }

    /// Release the compressed transport once it has been read, before restoring
    /// the adjacency, DFA and spatial tables.
    pub fn decode_owned(mut bytes: Vec<u8>) -> io::Result<Self> {
        let (metadata, offsets, transport) = read_archive(&bytes)?;
        bytes.truncate(offsets[4]);
        bytes.shrink_to_fit();
        Self::decode_tables(&bytes, offsets, metadata, transport)
    }

    fn decode_tables(
        bytes: &[u8],
        offsets: [usize; 6],
        metadata: Metadata,
        transport: Transport,
    ) -> io::Result<Self> {
        let (offsets_csr, adjacent) = read_csr(&bytes[offsets[1]..offsets[2]], &transport)?;
        let automaton = read_dfa(&bytes[offsets[2]..offsets[3]], &transport)?;
        let spatial = read_spatial(&bytes[offsets[3]..offsets[4]], &transport)?;
        Ok(Self::from_tables(
            transport,
            metadata.extract_bounds,
            offsets_csr,
            adjacent,
            automaton,
            spatial,
        ))
    }

    fn validate_bounds(&self) -> io::Result<()> {
        if self.bounds.is_some_and(|bounds| !valid_bounds(bounds)) {
            return Err(invalid("invalid extract bounds"));
        }
        Ok(())
    }
}

fn read_archive(bytes: &[u8]) -> io::Result<(Metadata, [usize; 6], Transport)> {
    let compressed_transport = if bytes.starts_with(MAGIC_V2) {
        true
    } else if bytes.starts_with(MAGIC_V1) {
        false
    } else {
        return Err(invalid("unknown OMG format"));
    };
    let mut header = Reader(
        bytes
            .get(8..HEADER_LEN)
            .ok_or_else(|| invalid("incomplete header"))?,
    );
    let mut offsets = [0; 6];
    for offset in &mut offsets {
        *offset = header.index()?;
    }
    if offsets[0] != HEADER_LEN || offsets[5] != bytes.len() || !ordered(&offsets) {
        return Err(invalid("invalid OMG section offsets"));
    }
    let transport_bytes = &bytes[offsets[4]..offsets[5]];
    let metadata: Metadata = serde_json::from_slice(&bytes[offsets[0]..offsets[1]])?;
    let transport: Transport = if compressed_transport {
        let malformed = |err| invalid(&format!("invalid compressed OMG transport: {err}"));
        let (size, body) =
            lz4_flex::block::uncompressed_size(transport_bytes).map_err(malformed)?;
        if size > MAX_DECOMPRESSED_TRANSPORT_BYTES {
            return Err(invalid("OMG transport exceeds the decompressed size limit"));
        }
        #[cfg(target_arch = "wasm32")]
        {
            let csr = &bytes[offsets[1]..offsets[2]];
            let mut reader = Reader(csr);
            let offsets_count = reader.index()?;
            let edge_count = reader
                .0
                .len()
                .div_euclid(8)
                .checked_sub(offsets_count)
                .filter(|count| count % 2 == 0)
                .ok_or_else(|| invalid("invalid adjacency table length"))?
                / 2;
            let node_count = offsets_count
                .checked_sub(1)
                .ok_or_else(|| invalid("invalid adjacency table length"))?;
            archive_stream::decode(body, size, node_count, edge_count)?
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut raw = Vec::new();
            raw.try_reserve_exact(size).map_err(|_| {
                io::Error::new(
                    ErrorKind::OutOfMemory,
                    "OMG transport allocation exceeds available memory",
                )
            })?;
            raw.resize(size, 0);
            if lz4_flex::block::decompress_into(body, &mut raw).map_err(malformed)? != size {
                return Err(invalid("OMG transport size does not match its prefix"));
            }
            serde_json::from_slice(&raw)?
        }
    } else {
        serde_json::from_slice(transport_bytes)?
    };
    if metadata.release_id.is_empty() || metadata.release_id != transport.release_id {
        return Err(invalid("invalid or inconsistent release ID"));
    }
    validate_transport(&transport)?;
    if metadata
        .extract_bounds
        .is_some_and(|bounds| !valid_bounds(bounds))
    {
        return Err(invalid("invalid extract bounds"));
    }
    Ok((metadata, offsets, transport))
}

fn valid_bounds([w, s, e, n]: [f64; 4]) -> bool {
    valid_coord([w, s]) && valid_coord([e, n]) && w <= e && s <= n
}

fn validate_transport(transport: &Transport) -> io::Result<()> {
    if transport.nodes.iter().any(|node| !valid_coord(node.point)) {
        return Err(invalid("invalid transport node coordinates"));
    }
    let mut ids = BTreeSet::new();
    for original in &transport.originals {
        if original.gers_id.is_empty()
            || !ids.insert(&original.gers_id)
            || !original.line.is_valid()
        {
            return Err(invalid("invalid original segment"));
        }
    }
    for edge in &transport.edges {
        if edge.original >= transport.originals.len()
            || edge.start_node >= transport.nodes.len()
            || edge.end_node >= transport.nodes.len()
            || !(0.0..=1.0).contains(&edge.start)
            || !(0.0..=1.0).contains(&edge.end)
            || edge.start >= edge.end
        {
            return Err(invalid("invalid edge reference or original range"));
        }
    }
    for restriction in &transport.restrictions {
        if restriction.edges.len() < 2
            || restriction
                .edges
                .iter()
                .any(|edge| edge.edge >= transport.edges.len())
            || restriction
                .edges
                .windows(2)
                .any(|pair| transport.ends(pair[0]).1 != transport.ends(pair[1]).0)
        {
            return Err(invalid("invalid prohibited transition edge sequence"));
        }
    }
    Ok(())
}

fn read_csr(section: &[u8], transport: &Transport) -> io::Result<(Vec<usize>, Vec<EdgeId>)> {
    let mut reader = Reader(section);
    let count = reader.index()?;
    let edge_count = transport.edges.len().saturating_mul(2);
    if count != transport.nodes.len() + 1 || reader.0.len() / 8 != count.saturating_add(edge_count)
    {
        return Err(invalid("invalid adjacency table length"));
    }
    let offsets = (0..count)
        .map(|_| reader.index())
        .collect::<io::Result<Vec<_>>>()?;
    if offsets[0] != 0 || offsets[count - 1] != edge_count || !ordered(&offsets) {
        return Err(invalid("invalid adjacency offsets"));
    }
    let adjacent = (0..edge_count)
        .map(|_| reader.edge(transport.edges.len()))
        .collect::<io::Result<Vec<_>>>()?;
    let mut seen = vec![false; edge_count];
    for (node, range) in offsets.windows(2).enumerate() {
        for &edge in &adjacent[range[0]..range[1]] {
            let index = edge.edge * 2 + edge.direction as usize;
            if transport.ends(edge).0 != node || std::mem::replace(&mut seen[index], true) {
                return Err(invalid("invalid adjacency references"));
            }
        }
    }
    if !reader.0.is_empty() {
        return Err(invalid("extra bytes in adjacency table"));
    }
    Ok((offsets, adjacent))
}

fn read_dfa(section: &[u8], transport: &Transport) -> io::Result<Automaton> {
    let mut reader = Reader(section);
    let count = reader.index()?;
    if count == 0 || count > reader.0.len() / 24 {
        return Err(invalid("invalid restriction state count"));
    }
    let mut failures = Vec::new();
    let mut arc_offsets = Vec::new();
    let mut output_offsets = Vec::new();
    for _ in 0..count {
        failures.push(reader.index()?);
        arc_offsets.push(reader.index()?);
        output_offsets.push(reader.index()?);
    }
    arc_offsets.push(reader.index()?);
    output_offsets.push(reader.index()?);
    if arc_offsets[0] != 0
        || output_offsets[0] != 0
        || !ordered(&arc_offsets)
        || !ordered(&output_offsets)
    {
        return Err(invalid("invalid DFA offsets"));
    }
    let arc_count = arc_offsets[count];
    let match_count = output_offsets[count];
    if arc_count > reader.0.len() / 16 {
        return Err(invalid("invalid DFA transition count"));
    }
    let arcs = (0..arc_count)
        .map(|_| Ok((reader.edge(transport.edges.len())?, reader.index()?)))
        .collect::<io::Result<Vec<_>>>()?;
    if match_count != reader.0.len() / 8 {
        return Err(invalid("invalid DFA match count"));
    }
    let matched = (0..match_count)
        .map(|_| reader.index())
        .collect::<io::Result<Vec<_>>>()?;
    if !reader.0.is_empty() {
        return Err(invalid("extra bytes in DFA table"));
    }
    let mut states = Vec::with_capacity(count);
    for i in 0..count {
        let by_edge = &arcs[arc_offsets[i]..arc_offsets[i + 1]];
        let next: BTreeMap<_, _> = by_edge.iter().copied().collect();
        if next.len() != by_edge.len() {
            return Err(invalid("duplicate DFA transition"));
        }
        states.push(DfaState {
            fail: failures[i],
            next,
            matched: matched[output_offsets[i]..output_offsets[i + 1]].to_vec(),
        });
    }
    let automaton = Automaton { states };
    if automaton != Automaton::new(&transport.restrictions) {
        return Err(invalid("DFA does not match the prohibited transitions"));
    }
    Ok(automaton)
}

fn read_spatial(section: &[u8], transport: &Transport) -> io::Result<Vec<SpatialNode>> {
    const ROW_LEN: usize = 56;
    let edge_count = transport.edges.len();
    let count = edge_count.saturating_mul(2).saturating_sub(1);
    if section.len() / ROW_LEN != count || section.len() % ROW_LEN != 0 {
        return Err(invalid("invalid spatial index length"));
    }
    let mut reader = Reader(section);
    let mut nodes = Vec::with_capacity(count);
    let mut leaves = vec![false; edge_count];
    let mut parents = vec![false; count];
    for index in 0..count {
        let mut bounds = [0.0; 4];
        for value in &mut bounds {
            *value = f64::from_bits(reader.value()?);
        }
        let left = reader.value()?;
        let right = reader.value()?;
        let edge = reader.index()?;
        if !valid_bounds(bounds) || edge >= edge_count {
            return Err(invalid("invalid spatial index entry"));
        }
        let children = if left == ABSENT && right == ABSENT {
            if std::mem::replace(&mut leaves[edge], true) {
                return Err(invalid("duplicate spatial leaf"));
            }
            let part = &transport.edges[edge];
            let [w, s, e, n] = bounds;
            // These node coordinates were included verbatim when building the leaf.
            for id in [part.start_node, part.end_node] {
                let [x, y] = transport.nodes[id].point;
                if x < w || x > e || y < s || y > n {
                    return Err(invalid("spatial leaf does not contain edge endpoint"));
                }
            }
            None
        } else {
            let [left, right] = [to_index(left)?, to_index(right)?];
            for child in [left, right] {
                if child <= index || child >= count || parents[child] {
                    return Err(invalid("invalid spatial child reference"));
                }
                parents[child] = true;
            }
            Some([left, right])
        };
        nodes.push(SpatialNode {
            bounds,
            children,
            edge,
        });
    }
    if leaves.iter().any(|leaf| !leaf) || parents.iter().skip(1).any(|parent| !parent) {
        return Err(invalid("incomplete spatial index"));
    }
    for node in &nodes {
        if let Some(children) = node.children {
            let [w, s, e, n] = node.bounds;
            for child in children {
                let [cw, cs, ce, cn] = nodes[child].bounds;
                if cw < w || cs < s || ce > e || cn > n {
                    return Err(invalid("spatial bounds do not contain child"));
                }
            }
        }
    }
    Ok(nodes)
}

fn put(buffer: &mut Vec<u8>, value: u64) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn put_edge(buffer: &mut Vec<u8>, edge: EdgeId) {
    put(
        buffer,
        ((edge.edge as u64) << 1) | u64::from(edge.direction == Direction::Backward),
    );
}

fn to_index(value: u64) -> io::Result<usize> {
    usize::try_from(value).map_err(|_| invalid("index exceeds this platform's address space"))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn ordered(values: &[usize]) -> bool {
    values.windows(2).all(|pair| pair[0] <= pair[1])
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn value(&mut self) -> io::Result<u64> {
        let (head, tail) = self
            .0
            .split_first_chunk::<8>()
            .ok_or_else(|| invalid("incomplete index entry"))?;
        self.0 = tail;
        Ok(u64::from_le_bytes(*head))
    }

    fn index(&mut self) -> io::Result<usize> {
        to_index(self.value()?)
    }

    fn edge(&mut self, edge_count: usize) -> io::Result<EdgeId> {
        let value = self.value()?;
        let edge = to_index(value >> 1)?;
        if edge >= edge_count {
            return Err(invalid("edge index out of bounds"));
        }
        let direction = if value & 1 == 0 {
            Direction::Forward
        } else {
            Direction::Backward
        };
        Ok(EdgeId { edge, direction })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v2_tile() -> Vec<u8> {
        let features = overture_schema::parse_fixtures(include_str!(
            "../../../bins/shirube/tests/fixtures/overture.jsonl"
        ))
        .unwrap();
        let transport = transport_ir::build("synthetic", &features).unwrap();
        MatchGraph::new(transport, None).encode().unwrap()
    }

    fn offset(bytes: &[u8], section: usize) -> usize {
        let start = 8 + section * 8;
        u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap()) as usize
    }

    fn set_offset(bytes: &mut [u8], section: usize, offset: usize) {
        let start = 8 + section * 8;
        bytes[start..start + 8].copy_from_slice(&(offset as u64).to_le_bytes());
    }

    fn assert_invalid(bytes: &[u8], message: &str) {
        let error = MatchGraph::decode(bytes)
            .err()
            .expect("invalid OMG accepted");
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(error.to_string().contains(message), "{error}");
    }

    #[test]
    fn reads_v1_and_v2_graphs_and_v2_transport() {
        let mut v1 = v2_tile();
        let v2 = MatchGraph::decode(&v1).unwrap();
        let transport = MatchGraph::decode_transport(&v1).unwrap();
        let (size, compressed) = lz4_flex::block::uncompressed_size(&v1[offset(&v1, 4)..]).unwrap();
        let streamed = archive_stream::decode(
            compressed,
            size,
            transport.nodes.len(),
            transport.edges.len(),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_vec(&streamed).unwrap(),
            serde_json::to_vec(&transport).unwrap()
        );
        let expected = v2.encode().unwrap();
        assert_eq!(
            MatchGraph::decode_owned(v1.clone())
                .unwrap()
                .encode()
                .unwrap(),
            expected
        );
        assert_eq!(v2.release_id(), "synthetic");
        assert!(!transport.edges.is_empty());
        assert_eq!(v2.transport().edges.len(), transport.edges.len());

        let start = offset(&v1, 4);
        let raw = lz4_flex::block::decompress_size_prepended(&v1[start..]).unwrap();
        v1[..8].copy_from_slice(MAGIC_V1);
        v1.truncate(start);
        v1.extend(raw);
        let end = v1.len();
        set_offset(&mut v1, 5, end);
        assert_eq!(MatchGraph::decode(&v1).unwrap().encode().unwrap(), expected);
        assert_eq!(
            MatchGraph::decode_transport(&v1).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        assert_eq!(
            MatchGraph::decode_owned(v1).unwrap().encode().unwrap(),
            expected
        );
    }

    #[test]
    fn rejects_invalid_magic_header_and_offsets() {
        let bytes = v2_tile();
        let mut corrupt = bytes.clone();
        corrupt[0] = 0;
        assert_invalid(&corrupt, "unknown OMG format");
        assert_invalid(&bytes[..HEADER_LEN - 1], "incomplete header");
        let mut corrupt = bytes.clone();
        let previous = offset(&bytes, 2);
        set_offset(&mut corrupt, 3, previous - 1);
        assert_invalid(&corrupt, "invalid OMG section offsets");
        assert_invalid(&bytes[..bytes.len() - 1], "invalid OMG section offsets");
    }

    #[test]
    fn rejects_invalid_lz4_size_and_truncated_body() {
        let bytes = v2_tile();
        let transport = offset(&bytes, 4);
        let mut corrupt = bytes.clone();
        corrupt[transport..transport + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_invalid(&corrupt, "exceeds the decompressed size limit");

        let mut corrupt = bytes.clone();
        let size = u32::from_le_bytes(bytes[transport..transport + 4].try_into().unwrap());
        corrupt[transport..transport + 4].copy_from_slice(&(size + 1).to_le_bytes());
        assert_invalid(&corrupt, "size does not match its prefix");

        let mut corrupt = bytes;
        corrupt.pop();
        let end = corrupt.len();
        set_offset(&mut corrupt, 5, end);
        assert_invalid(&corrupt, "invalid compressed OMG transport");
    }

    #[test]
    fn rejects_leaf_missing_an_endpoint() {
        let mut bytes = v2_tile();
        let spatial = offset(&bytes, 3);
        let transport = offset(&bytes, 4);
        let leaf = bytes[spatial..transport]
            .chunks_exact_mut(56)
            .find(|row| row[32..48].iter().all(|&byte| byte == 0xff))
            .unwrap();
        let west = leaf[..8].to_vec();
        leaf[16..24].copy_from_slice(&west);
        assert_invalid(&bytes, "spatial leaf does not contain edge endpoint");
    }
}
