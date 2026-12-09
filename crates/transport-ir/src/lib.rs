//! Shared topology, original WGS84 linear reference and ordered travel rules.

mod access;
mod geodesy;
mod route_cost;

pub use access::*;
pub use geodesy::*;
use overture_schema::{
    AccessRule, Between, Feature, Geometry, Names, ProhibitedTransition, Segment, SpeedRule,
    valid_coord,
};
pub use overture_schema::{Condition, Coord, Direction, Mode};
pub use route_cost::{EdgeCost, Metric, RouteMode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
    ops::Range,
};

const CONNECTOR_ERROR_M: f64 = 1.0;
const PROJECTION_MARGIN_M: f64 = 0.20;
const BOUNDARY_SNAP_M: f64 = 0.05;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transport {
    pub release_id: String,
    pub nodes: Vec<Node>,
    pub originals: Vec<Original>,
    pub edges: Vec<Edge>,
    pub restrictions: Vec<Restriction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub point: Coord,
    pub connector_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Original {
    pub gers_id: String,
    pub line: MeasuredLine,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    pub original: usize,
    pub start_node: usize,
    pub end_node: usize,
    pub start: f64,
    pub end: f64,
    #[cfg(not(target_arch = "wasm32"))]
    pub attributes: Attributes,
    #[cfg(target_arch = "wasm32")]
    pub attributes: std::rc::Rc<Attributes>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attributes {
    pub class: String,
    pub subclass: Option<String>,
    pub flags: BTreeSet<String>,
    pub speeds: Vec<SpeedRule>,
    pub level: Option<i32>,
    pub names: Option<Names>,
    pub access_rules: Vec<AccessRule>,
    pub destinations: Vec<Value>,
    pub surface: Option<String>,
}

/// Adjacent edges frequently repeat the same names, access rules and speeds.
/// Keep one allocation per distinct set while decoding a tile in a Worker.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct AttributePool {
    entries: std::collections::HashMap<u64, std::rc::Rc<Attributes>>,
    scratch: Vec<u8>,
}

#[cfg(target_arch = "wasm32")]
impl AttributePool {
    pub fn share(&mut self, edge: &mut Edge) {
        use std::{
            collections::hash_map::{DefaultHasher, Entry},
            hash::Hasher,
            rc::Rc,
        };
        self.scratch.clear();
        // All attribute fields originate in JSON and the output is an in-memory Vec.
        serde_json::to_writer(&mut self.scratch, &edge.attributes)
            .expect("serialize road attributes");
        let mut hash = DefaultHasher::new();
        hash.write(&self.scratch);
        match self.entries.entry(hash.finish()) {
            Entry::Occupied(entry) if **entry.get() == *edge.attributes => {
                edge.attributes = Rc::clone(entry.get());
            }
            Entry::Vacant(entry) => {
                entry.insert(Rc::clone(&edge.attributes));
            }
            _ => {} // Hash collisions retain the original attributes.
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EdgeId {
    pub edge: usize,
    pub direction: Direction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Restriction {
    pub edges: Vec<EdgeId>,
    pub when: Condition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GersInterval {
    pub gers_id: String,
    pub between_start: f64,
    pub between_end: f64,
    pub direction: Direction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildError {
    pub feature: String,
    pub reason: String,
}

impl fmt::Display for BuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.feature, self.reason)
    }
}

impl Error for BuildError {}

/// Tile-local edge and connector indexes for comparing source turn rules.
pub struct TurnRuleResolver<'a> {
    transport: &'a Transport,
    segments: BTreeMap<&'a str, Range<usize>>,
    connectors: BTreeMap<&'a str, usize>,
}

impl TurnRuleResolver<'_> {
    /// An absent origin, segment or connector means the tile cannot contain the rule.
    pub fn resolve(
        &self,
        origin: &str,
        rule: &ProhibitedTransition,
    ) -> Result<Option<Vec<Restriction>>, BuildError> {
        if !self.segments.contains_key(origin)
            || rule.sequence.iter().any(|step| {
                !self.segments.contains_key(step.segment_id.as_str())
                    || !self.connectors.contains_key(step.connector_id.as_str())
            })
        {
            return Ok(None);
        }
        self.transport
            .resolve(origin, rule, &self.segments, &self.connectors)
            .map(Some)
    }
}

impl Transport {
    pub fn build(release_id: &str, features: &[Feature]) -> Result<Self, BuildError> {
        let mut transport = Self {
            release_id: release_id.into(),
            nodes: Vec::new(),
            originals: Vec::new(),
            edges: Vec::new(),
            restrictions: Vec::new(),
        };
        let mut connectors = BTreeMap::new();
        let mut segments = BTreeMap::new();
        for feature in features {
            match feature {
                Feature::Connector(connector) => {
                    let id = &connector.common.id;
                    let Geometry::Point(point) = connector.common.geometry else {
                        return Err(error(id, "connector geometry must be a point"));
                    };
                    if !valid_coord(point) {
                        return Err(error(id, "invalid connector coordinate"));
                    }
                    if connectors
                        .insert(id.as_str(), transport.nodes.len())
                        .is_some()
                    {
                        return Err(error(id, "duplicate connector id"));
                    }
                    transport.nodes.push(Node {
                        point,
                        connector_id: Some(id.clone()),
                    });
                }
                Feature::Segment(segment) if segment.subtype == "road" => {
                    let id = &segment.common.id;
                    if segments.insert(id.as_str(), segment).is_some() {
                        return Err(error(id, "duplicate segment id"));
                    }
                }
                _ => {}
            }
        }
        let mut by_segment = BTreeMap::new();
        for (id, segment) in &segments {
            let first = transport.edges.len();
            transport.split(segment, &connectors)?;
            by_segment.insert(*id, first..transport.edges.len());
        }
        for (id, segment) in segments {
            for rule in &segment.prohibited_transitions {
                let resolved = transport.resolve(id, rule, &by_segment, &connectors)?;
                transport.restrictions.extend(resolved);
            }
        }
        Ok(transport)
    }

    pub fn turn_rule_resolver(&self) -> Result<TurnRuleResolver<'_>, BuildError> {
        let mut segments = BTreeMap::new();
        let mut first = 0;
        for group in self.edges.chunk_by(|a, b| a.original == b.original) {
            let id = self.originals[group[0].original].gers_id.as_str();
            let end = first + group.len();
            if segments.insert(id, first..end).is_some() {
                return Err(error(id, "original edges are not contiguous"));
            }
            first = end;
        }
        let connectors = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| Some((node.connector_id.as_deref()?, index)))
            .collect();
        Ok(TurnRuleResolver {
            transport: self,
            segments,
            connectors,
        })
    }

    pub fn ends(&self, directed: EdgeId) -> (usize, usize) {
        let edge = &self.edges[directed.edge];
        match directed.direction {
            Direction::Forward => (edge.start_node, edge.end_node),
            Direction::Backward => (edge.end_node, edge.start_node),
        }
    }

    pub fn edge_length(&self, directed: EdgeId) -> f64 {
        let edge = &self.edges[directed.edge];
        (edge.end - edge.start) * self.originals[edge.original].line.length()
    }

    pub fn edge_shape(&self, directed: EdgeId, from_fraction: f64, to_fraction: f64) -> Vec<Coord> {
        let edge = &self.edges[directed.edge];
        let mut shape = self.originals[edge.original]
            .line
            .slice(from_fraction, to_fraction);
        let endpoint = |fraction| {
            if fraction == edge.start {
                Some(self.nodes[edge.start_node].point)
            } else if fraction == edge.end {
                Some(self.nodes[edge.end_node].point)
            } else {
                None
            }
        };
        if let Some(point) = endpoint(from_fraction) {
            shape[0] = point;
        }
        if let Some(point) = endpoint(to_fraction) {
            *shape.last_mut().unwrap() = point;
        }
        shape
    }

    pub fn gers_interval(&self, directed: EdgeId, a: f64, b: f64) -> GersInterval {
        GersInterval {
            gers_id: self.originals[self.edges[directed.edge].original]
                .gers_id
                .clone(),
            between_start: a.min(b),
            between_end: a.max(b),
            direction: directed.direction,
        }
    }

    pub fn split(
        &mut self,
        segment: &Segment,
        connectors: &BTreeMap<&str, usize>,
    ) -> Result<(), BuildError> {
        let id = &segment.common.id;
        let Geometry::LineString(points) = &segment.common.geometry else {
            return Err(error(id, "road geometry must be a LineString"));
        };
        let line = MeasuredLine::new(points.clone()).map_err(|reason| error(id, reason))?;
        if segment.connectors.len() < 2 {
            return Err(error(id, "at least two connectors are required"));
        }
        let mut points = vec![(0.0, None), (1.0, None)];
        let mut connector_points = Vec::new();
        for reference in &segment.connectors {
            let &node = connectors
                .get(reference.connector_id.as_str())
                .ok_or_else(|| {
                    error(id, format!("missing connector {}", reference.connector_id))
                })?;
            let coordinate = self.nodes[node].point;
            let mut fraction = if let Some(at) = reference.at {
                if !(0.0..=1.0).contains(&at) {
                    return Err(error(
                        id,
                        format!("connector {} at is outside [0,1]", reference.connector_id),
                    ));
                }
                if distance(line.point_at(at), coordinate) > CONNECTOR_ERROR_M {
                    return Err(error(
                        id,
                        format!(
                            "connector {} does not agree with at",
                            reference.connector_id
                        ),
                    ));
                }
                at
            } else {
                let projections = line.project_range(coordinate, 0.0, 1.0);
                let Some(first) = projections
                    .first()
                    .filter(|p| p.distance <= CONNECTOR_ERROR_M)
                else {
                    return Err(error(
                        id,
                        format!(
                            "connector {} is too far from its segment",
                            reference.connector_id
                        ),
                    ));
                };
                if projections
                    .get(1)
                    .is_some_and(|second| second.distance - first.distance < PROJECTION_MARGIN_M)
                {
                    return Err(error(
                        id,
                        format!(
                            "ambiguous projection of connector {}",
                            reference.connector_id
                        ),
                    ));
                }
                first.fraction
            };
            // A supplied position is authoritative. Exact zeros use a single
            // representation so ordering and equality agree at the first cut.
            if fraction == 0.0 {
                fraction = 0.0;
            }
            connector_points.push(fraction);
            points.push((fraction, Some(node)));
        }
        let mut boundaries = vec![0.0, 1.0];
        let ranges = segment
            .access_restrictions
            .iter()
            .map(|r| r.between)
            .chain(segment.prohibited_transitions.iter().map(|r| r.between))
            .chain(segment.subclass_rules.iter().map(|r| r.between))
            .chain(segment.level_rules.iter().map(|r| r.between))
            .chain(segment.road_flags.iter().map(|r| r.between))
            .chain(segment.speed_limits.iter().map(|r| r.between))
            .chain(segment.road_surface.iter().map(|r| r.between));
        for [start, end] in ranges.flatten() {
            if !(0.0..=1.0).contains(&start) || !(start..=1.0).contains(&end) || start == end {
                return Err(error(
                    id,
                    "attribute range must have positive length inside [0,1]",
                ));
            }
            boundaries.extend([start, end]);
        }
        boundaries.sort_by(f64::total_cmp);
        boundaries.dedup();
        for triple in boundaries.windows(3) {
            let [low, boundary, high] = [triple[0], triple[1], triple[2]];
            let nearby = connector_points.iter().any(|&at| {
                low < at && at < high && (at - boundary).abs() * line.length() <= BOUNDARY_SNAP_M
            });
            let left = (low + boundary) / 2.0;
            let right = (boundary + high) / 2.0;
            if !nearby
                || attributes_at(segment, left) != attributes_at(segment, right)
                || segment
                    .prohibited_transitions
                    .iter()
                    .any(|r| covers(r.between, left) != covers(r.between, right))
            {
                points.push((boundary, None));
            }
        }
        points.sort_by(|(a, na), (b, nb)| a.total_cmp(b).then_with(|| nb.cmp(na)));
        let mut cuts: Vec<(f64, Option<usize>)> = Vec::with_capacity(points.len());
        for (at, node) in points {
            if let Some((prev, previous)) = cuts.last()
                && at == *prev
            {
                if node.is_some() && node != *previous {
                    return Err(error(id, "distinct connectors share one linear position"));
                }
                continue;
            }
            cuts.push((at, node));
        }
        let original = self.originals.len();
        let cuts = cuts
            .into_iter()
            .map(|(at, node)| {
                let node = node.unwrap_or_else(|| {
                    let node = self.nodes.len();
                    self.nodes.push(Node {
                        point: line.point_at(at),
                        connector_id: None,
                    });
                    node
                });
                (at, node)
            })
            .collect::<Vec<_>>();
        for pair in cuts.windows(2) {
            let [(start, start_node), (end, end_node)] = [pair[0], pair[1]];
            let start_point = self.nodes[start_node].point;
            let end_point = self.nodes[end_node].point;
            if distance(start_point, end_point) == 0.0 {
                let shape = line.slice(start, end);
                if shape[1..shape.len() - 1]
                    .iter()
                    .all(|&point| distance(start_point, point) == 0.0)
                {
                    return Err(error(id, "split edge collapses after connector snapping"));
                }
            }
            self.edges.push(Edge {
                original,
                start_node,
                end_node,
                start,
                end,
                attributes: attributes_at(segment, (start + end) / 2.0).into(),
            });
        }
        self.originals.push(Original {
            gers_id: id.clone(),
            line,
        });
        Ok(())
    }

    fn resolve(
        &self,
        origin: &str,
        rule: &ProhibitedTransition,
        segments: &BTreeMap<&str, Range<usize>>,
        connectors: &BTreeMap<&str, usize>,
    ) -> Result<Vec<Restriction>, BuildError> {
        let mut steps = Vec::new();
        for entry in &rule.sequence {
            let node = *connectors.get(entry.connector_id.as_str()).ok_or_else(|| {
                error(
                    origin,
                    format!(
                        "restriction references missing connector {}",
                        entry.connector_id
                    ),
                )
            })?;
            let edges = segments.get(entry.segment_id.as_str()).ok_or_else(|| {
                error(
                    origin,
                    format!(
                        "restriction references missing segment {}",
                        entry.segment_id
                    ),
                )
            })?;
            steps.push((node, edges));
        }
        let Some(&(first, _)) = steps.first() else {
            return Err(error(origin, "restriction sequence is empty"));
        };
        let mut paths: Vec<Vec<EdgeId>> = self
            .directed(segments[origin].clone())
            .filter(|&id| {
                let edge = &self.edges[id.edge];
                self.ends(id).1 == first
                    && covers(rule.between, (edge.start + edge.end) / 2.0)
                    && rule
                        .when
                        .heading
                        .is_none_or(|heading| id.direction == heading)
            })
            .map(|id| vec![id])
            .collect();
        for (i, &(entry, range)) in steps.iter().enumerate() {
            let exit = steps.get(i + 1).map(|step| step.0);
            let mut traversals = Vec::new();
            for outgoing in self
                .directed(range.clone())
                .filter(|&id| self.ends(id).0 == entry)
            {
                let mut traversal = vec![outgoing];
                if let Some(exit_node) = exit {
                    let mut current = outgoing;
                    while self.ends(current).1 != exit_node {
                        let next = match current.direction {
                            Direction::Forward => current.edge.checked_add(1),
                            Direction::Backward => current.edge.checked_sub(1),
                        };
                        let Some(next) = next.filter(|n| range.contains(n)) else {
                            break;
                        };
                        current.edge = next;
                        traversal.push(current);
                    }
                    if self.ends(current).1 != exit_node {
                        continue;
                    }
                } else if outgoing.direction != rule.final_heading {
                    continue;
                }
                traversals.push(traversal);
            }
            if traversals.is_empty() {
                return Err(error(
                    origin,
                    format!(
                        "restriction cannot traverse {} at {}",
                        rule.sequence[i].segment_id, rule.sequence[i].connector_id
                    ),
                ));
            }
            paths = paths
                .into_iter()
                .flat_map(|path| {
                    traversals.iter().map(move |via| {
                        let mut resolved = path.clone();
                        resolved.extend(via);
                        resolved
                    })
                })
                .collect();
        }
        if paths.is_empty() {
            return Err(error(
                origin,
                "restriction has no approaching edge in its scoped origin",
            ));
        }
        let mut when = rule.when.clone();
        when.heading = None;
        Ok(paths
            .into_iter()
            .map(|edges| Restriction {
                edges,
                when: when.clone(),
            })
            .collect())
    }

    fn directed(&self, edges: Range<usize>) -> impl Iterator<Item = EdgeId> {
        edges.flat_map(|edge| Direction::BOTH.map(|direction| EdgeId { edge, direction }))
    }
}

pub fn build(release_id: &str, features: &[Feature]) -> Result<Transport, BuildError> {
    Transport::build(release_id, features)
}

fn covers(range: Option<Between>, at: f64) -> bool {
    range.is_none_or(|[start, end]| (start..=end).contains(&at))
}

fn attributes_at(segment: &Segment, at: f64) -> Attributes {
    let flags: BTreeSet<String> = segment
        .road_flags
        .iter()
        .filter(|r| covers(r.between, at))
        .flat_map(|r| r.values.iter().cloned())
        .collect();
    let subclass = segment
        .subclass_rules
        .iter()
        .rev()
        .find(|r| covers(r.between, at))
        .map(|r| r.value.clone())
        .or_else(|| segment.subclass.clone())
        .or_else(|| flags.contains("is_link").then(|| "link".into()));
    let level = segment
        .level_rules
        .iter()
        .rev()
        .find(|r| covers(r.between, at))
        .map(|r| r.value);
    let surface = segment
        .road_surface
        .iter()
        .rev()
        .find(|r| covers(r.between, at))
        .map(|r| r.value.clone());
    let access_rules = segment
        .access_restrictions
        .iter()
        .filter(|r| covers(r.between, at))
        .cloned()
        .collect();
    let speeds = segment
        .speed_limits
        .iter()
        .filter(|r| covers(r.between, at))
        .cloned()
        .collect();
    Attributes {
        class: segment.class.clone(),
        subclass,
        flags,
        speeds,
        level,
        names: segment.names.clone(),
        access_rules,
        destinations: segment.destinations.clone(),
        surface,
    }
}

fn error(id: &str, reason: impl Into<String>) -> BuildError {
    BuildError {
        feature: id.into(),
        reason: reason.into(),
    }
}
