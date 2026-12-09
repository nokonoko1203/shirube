use crate::{Observation, ObservationLeg, Preset, great_circle};
use chrono::{DateTime, Datelike, Timelike};
use chrono_tz::Tz;
use overture_schema::{Coord, Mode};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, VecDeque},
};
use transport_ir::{Access, Direction, EdgeId, LocalTime, Restriction, Transport, TravelContext};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum BreakReason {
    NoCandidate,
    Unreachable,
    OutOfExtractBounds,
    SearchBudgetExceeded,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct Position {
    pub edge: EdgeId,
    pub fraction: f64,
    pub point: Coord,
    pub distance_m: f64,
    pub projection_ambiguous: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct Traversal {
    pub edge: EdgeId,
    pub from: f64,
    pub to: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Route {
    pub traversals: Vec<Traversal>,
    pub distance_m: f64,
    pub restriction_state: usize,
    pub access_unknown: bool,
    pub violations: usize,
}

#[derive(Clone, Debug)]
pub struct SearchOutcome {
    /// Aligned to the requested targets, with one minimum-distance route per restriction state.
    pub routes: Vec<BTreeMap<usize, Route>>,
    pub expanded: usize,
    pub truncated: bool,
    pub reached_extract_boundary: bool,
}

#[derive(Debug)]
pub struct MatchGraph {
    pub(crate) transport: Transport,
    pub(crate) bounds: Option<[f64; 4]>,
    pub(crate) offsets: Vec<usize>,
    pub(crate) adjacent: Vec<EdgeId>,
    pub(crate) automaton: Automaton,
    pub(crate) spatial: Vec<SpatialNode>,
    components: Vec<usize>,
    reached_states_by_edge: BTreeMap<EdgeId, usize>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Automaton {
    pub(crate) states: Vec<DfaState>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct DfaState {
    pub(crate) next: BTreeMap<EdgeId, usize>,
    pub(crate) fail: usize,
    pub(crate) matched: Vec<usize>,
}

impl Automaton {
    pub fn new(restrictions: &[Restriction]) -> Self {
        let mut states = vec![DfaState::default()];
        for (index, restriction) in restrictions.iter().enumerate() {
            let mut state = 0;
            for &symbol in &restriction.edges {
                state = if let Some(&next) = states[state].next.get(&symbol) {
                    next
                } else {
                    let next = states.len();
                    states.push(DfaState::default());
                    states[state].next.insert(symbol, next);
                    next
                };
            }
            states[state].matched.push(index);
        }
        let mut pending: VecDeque<_> = states[0].next.values().copied().collect();
        while let Some(parent) = pending.pop_front() {
            for (symbol, child) in states[parent].next.clone() {
                let mut fail = states[parent].fail;
                while fail != 0 && !states[fail].next.contains_key(&symbol) {
                    fail = states[fail].fail;
                }
                fail = states[fail].next.get(&symbol).copied().unwrap_or(0);
                states[child].fail = fail;
                let inherited = states[fail].matched.clone();
                states[child].matched.extend(inherited);
                pending.push_back(child);
            }
        }
        Self { states }
    }

    pub fn advance(&self, mut state: usize, edge: EdgeId) -> usize {
        loop {
            if let Some(&next) = self.states[state].next.get(&edge) {
                return next;
            }
            if state == 0 {
                return 0;
            }
            state = self.states[state].fail;
        }
    }

    pub fn matched(&self, state: usize) -> &[usize] {
        &self.states[state].matched
    }

    /// Check prefixes that remain active, including suffixes on failure links.
    pub fn has_pending(&self, mut state: usize, pending: impl Fn(usize) -> bool) -> bool {
        while state != 0 {
            if pending(state) {
                return true;
            }
            state = self.states[state].fail;
        }
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpatialNode {
    pub(crate) bounds: [f64; 4],
    pub(crate) children: Option<[usize; 2]>,
    pub(crate) edge: usize,
}

fn merge_bounds(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn around(point: Coord, radius: f64) -> [f64; 4] {
    // A conservative lower bound on WGS84 metres per latitude degree.
    let lat_span = radius / 110_000.0;
    let south = (point[1] - lat_span).max(-90.0);
    let north = (point[1] + lat_span).min(90.0);
    let lon_span = (lat_span / south.abs().max(north.abs()).to_radians().cos()).min(180.0);
    let (west, east) = (point[0] - lon_span, point[0] + lon_span);
    if west < -180.0 || east > 180.0 {
        [-180.0, south, 180.0, north]
    } else {
        [west, south, east, north]
    }
}

fn add_spatial(nodes: &mut Vec<SpatialNode>, leaves: &mut [SpatialNode]) -> usize {
    let index = nodes.len();
    let bounds = leaves
        .iter()
        .map(|leaf| leaf.bounds)
        .reduce(merge_bounds)
        .unwrap();
    let edge = leaves[0].edge;
    nodes.push(SpatialNode {
        bounds,
        children: None,
        edge,
    });
    if leaves.len() > 1 {
        let axis = usize::from(bounds[3] - bounds[1] > bounds[2] - bounds[0]);
        let split = leaves.len() / 2;
        leaves.select_nth_unstable_by(split, |a, b| {
            (a.bounds[axis] + a.bounds[axis + 2])
                .total_cmp(&(b.bounds[axis] + b.bounds[axis + 2]))
                .then(a.edge.cmp(&b.edge))
        });
        let (left, right) = leaves.split_at_mut(split);
        let children = [add_spatial(nodes, left), add_spatial(nodes, right)];
        nodes[index].children = Some(children);
    }
    index
}

impl MatchGraph {
    pub fn new(transport: Transport, bounds: Option<[f64; 4]>) -> Self {
        let mut by_node = vec![Vec::new(); transport.nodes.len()];
        let mut leaves = Vec::with_capacity(transport.edges.len());
        for (edge, part) in transport.edges.iter().enumerate() {
            let forward = EdgeId {
                edge,
                direction: Direction::Forward,
            };
            by_node[part.start_node].push(forward);
            by_node[part.end_node].push(EdgeId {
                edge,
                direction: Direction::Backward,
            });

            let original = &transport.originals[part.original].line;
            let shape = original.slice(part.start, part.end);
            let bounds = shape
                .windows(2)
                .map(|pair| {
                    let radius = great_circle(pair[0], pair[1]) * 1.006;
                    around(pair[0], radius)
                })
                .chain([
                    around(transport.nodes[part.start_node].point, 0.0),
                    around(transport.nodes[part.end_node].point, 0.0),
                ])
                .reduce(merge_bounds)
                .unwrap();
            leaves.push(SpatialNode {
                bounds,
                children: None,
                edge,
            });
        }
        let mut offsets = Vec::with_capacity(by_node.len() + 1);
        let mut adjacent = Vec::with_capacity(transport.edges.len() * 2);
        offsets.push(0);
        for edges in by_node {
            adjacent.extend(edges);
            offsets.push(adjacent.len());
        }
        let mut spatial = Vec::new();
        if !leaves.is_empty() {
            add_spatial(&mut spatial, &mut leaves);
        }
        let automaton = Automaton::new(&transport.restrictions);
        Self::from_tables(transport, bounds, offsets, adjacent, automaton, spatial)
    }

    pub(crate) fn from_tables(
        transport: Transport,
        bounds: Option<[f64; 4]>,
        offsets: Vec<usize>,
        adjacent: Vec<EdgeId>,
        automaton: Automaton,
        spatial: Vec<SpatialNode>,
    ) -> Self {
        let mut components = vec![usize::MAX; transport.nodes.len()];
        for node in 0..components.len() {
            if components[node] != usize::MAX {
                continue;
            }
            components[node] = node;
            let mut pending = vec![node];
            while let Some(current) = pending.pop() {
                for &edge in &adjacent[offsets[current]..offsets[current + 1]] {
                    let next = transport.ends(edge).1;
                    if components[next] == usize::MAX {
                        components[next] = node;
                        pending.push(next);
                    }
                }
            }
        }
        let mut reached_states_by_edge = BTreeMap::new();
        for state in &automaton.states {
            for &edge in state.next.keys() {
                *reached_states_by_edge.entry(edge).or_default() += 1;
            }
        }
        Self {
            transport,
            bounds,
            offsets,
            adjacent,
            automaton,
            spatial,
            components,
            reached_states_by_edge,
        }
    }

    pub fn release_id(&self) -> &str {
        &self.transport.release_id
    }

    pub fn transport(&self) -> &Transport {
        &self.transport
    }

    pub fn contains(&self, point: Coord) -> bool {
        self.bounds
            .is_none_or(|[w, s, e, n]| (w..=e).contains(&point[0]) && (s..=n).contains(&point[1]))
    }

    pub fn bounds(&self) -> Option<[f64; 4]> {
        self.bounds
    }

    pub fn outgoing(&self, node: usize) -> &[EdgeId] {
        &self.adjacent[self.offsets[node]..self.offsets[node + 1]]
    }

    pub fn automaton(&self) -> &Automaton {
        &self.automaton
    }

    pub fn nearby_edges(&self, point: Coord, radius: f64) -> Vec<usize> {
        if self.spatial.is_empty() || !self.contains(point) {
            return Vec::new();
        }
        let [west, south, east, north] = around(point, radius);
        let mut pending = vec![0];
        let mut edges = Vec::new();
        while let Some(index) = pending.pop() {
            let item = self.spatial[index];
            let [left, bottom, right, top] = item.bounds;
            if west > right || east < left || south > top || north < bottom {
                continue;
            }
            if let Some(children) = item.children {
                pending.extend(children);
            } else {
                edges.push(item.edge);
            }
        }
        edges
    }

    pub(crate) fn seed(&self, edge: EdgeId) -> usize {
        self.automaton.advance(0, edge)
    }

    pub(crate) fn candidates(
        &self,
        obs: &Observation,
        context: &SearchContext,
        preset: &Preset,
        mut denied: Option<&mut Vec<Position>>,
    ) -> Vec<Position> {
        let radius = preset.candidate_radius_m;
        let mut candidates = Vec::new();
        let context_at_point = context.at(0.0);
        for index in self.nearby_edges(obs.point, radius) {
            let edge = &self.transport.edges[index];
            let original = &self.transport.originals[edge.original].line;
            let projections = original.project_range(obs.point, edge.start, edge.end);
            for (i, projection) in projections.iter().enumerate() {
                if projection.distance > radius {
                    break;
                }
                if !self.contains(projection.point) {
                    continue;
                }
                let projection_ambiguous = projections.iter().enumerate().any(|(j, other)| {
                    i != j
                        && (other.distance - projection.distance).abs() < 0.25
                        && (other.fraction - projection.fraction).abs() * original.length() > 0.50
                });
                for direction in [Direction::Forward, Direction::Backward] {
                    let candidate = Position {
                        edge: EdgeId {
                            edge: index,
                            direction,
                        },
                        fraction: projection.fraction,
                        point: projection.point,
                        distance_m: projection.distance,
                        projection_ambiguous,
                    };
                    if !context.diagnostic
                        && edge.access(&context_at_point, direction) == Access::Denied
                    {
                        if let Some(denied) = denied.as_deref_mut() {
                            denied.push(candidate);
                        }
                    } else {
                        candidates.push(candidate);
                    }
                }
            }
        }
        candidates.sort_by(|a, b| {
            a.distance_m
                .total_cmp(&b.distance_m)
                .then(a.edge.cmp(&b.edge))
                .then(a.fraction.total_cmp(&b.fraction))
        });
        let mut diversity = BTreeSet::new();
        let mut distinct = Vec::new();
        let mut shared = Vec::new();
        for candidate in candidates {
            let edge = &self.transport.edges[candidate.edge.edge];
            let attr = &edge.attributes;
            if diversity.insert((
                &attr.class,
                &attr.subclass,
                self.components[edge.start_node],
                candidate.edge.direction,
            )) {
                distinct.push(candidate);
            } else {
                shared.push(candidate);
            }
        }
        distinct.extend(shared);
        distinct.truncate(preset.max_candidates);
        distinct
    }

    fn edge_limit(&self, edge: EdgeId) -> (f64, f64) {
        let part = &self.transport.edges[edge.edge];
        match edge.direction {
            Direction::Forward => (part.start, part.end),
            Direction::Backward => (part.end, part.start),
        }
    }

    pub(crate) fn one_to_many(
        &self,
        origin: Position,
        restriction_state: usize,
        targets: &[Position],
        context: &SearchContext,
        preset: &Preset,
    ) -> SearchOutcome {
        let mut result = SearchOutcome {
            routes: vec![BTreeMap::new(); targets.len()],
            expanded: 0,
            truncated: false,
            reached_extract_boundary: false,
        };
        let mut target_edges: BTreeMap<EdgeId, Vec<(usize, f64)>> = BTreeMap::new();
        let mut unsettled_targets = 0;
        for (index, target) in targets.iter().enumerate() {
            target_edges
                .entry(target.edge)
                .or_default()
                .push((index, target.fraction));
            // After reading an edge symbol, only prefixes ending with that
            // symbol or the root state can be active.
            unsettled_targets += self
                .reached_states_by_edge
                .get(&target.edge)
                .copied()
                .unwrap_or(0);
            unsettled_targets +=
                usize::from(!self.automaton.states[0].next.contains_key(&target.edge));
        }
        if unsettled_targets == 0 {
            return result;
        }

        let legality = Legality::default().add(
            self.transport.edges[origin.edge.edge].access(&context.at(0.0), origin.edge.direction),
        );
        if legality.violations > 0 && !context.diagnostic {
            return result;
        }
        let initial = Label {
            edge: origin.edge,
            from: origin.fraction,
            state: restriction_state,
            distance: 0.0,
            previous: None,
            legality,
        };
        let mut labels = vec![initial];
        let mut heap = BinaryHeap::from([QueueEntry::new(initial, 0)]);
        let mut best = HashMap::new();

        while let Some(entry) = heap.pop() {
            let current = labels[entry.label];
            if current.previous.is_some()
                && best.get(&(current.edge, current.state)) != Some(&entry.label)
            {
                continue;
            }
            if result.expanded >= preset.max_expansions {
                result.truncated = true;
                break;
            }
            result.expanded += 1;
            let (_, end) = self.edge_limit(current.edge);
            let edge = &self.transport.edges[current.edge.edge];
            let origin_length = self.transport.originals[edge.original].line.length();
            if let Some(matches) = target_edges.get(&current.edge) {
                for &(index, fraction) in matches {
                    if !(current.from.min(end)..=current.from.max(end)).contains(&fraction) {
                        continue;
                    }
                    let distance_m =
                        current.distance + (fraction - current.from).abs() * origin_length;
                    if distance_m > preset.max_distance_m {
                        result.truncated = true;
                        continue;
                    }
                    let slot = &mut result.routes[index];
                    let key = (current.legality.violations, distance_m);
                    if slot
                        .get(&current.state)
                        .is_some_and(|route| (route.violations, route.distance_m) <= key)
                    {
                        continue;
                    }
                    let mut traversals = vec![Traversal {
                        edge: current.edge,
                        from: current.from,
                        to: fraction,
                    }];
                    let mut previous = current.previous;
                    while let Some(index) = previous {
                        let label = labels[index];
                        traversals.push(Traversal {
                            edge: label.edge,
                            from: label.from,
                            to: self.edge_limit(label.edge).1,
                        });
                        previous = label.previous;
                    }
                    traversals.reverse();
                    if slot
                        .insert(
                            current.state,
                            Route {
                                traversals,
                                distance_m,
                                restriction_state: current.state,
                                access_unknown: current.legality.unknown,
                                violations: current.legality.violations,
                            },
                        )
                        .is_none()
                    {
                        unsettled_targets -= 1;
                    }
                }
            }
            if unsettled_targets == 0 {
                result.truncated = false;
                break;
            }
            let node = self.transport.ends(current.edge).1;
            let distance = current.distance + (end - current.from).abs() * origin_length;
            if distance > preset.max_distance_m {
                result.truncated = true;
                continue;
            }
            let point = self.transport.nodes[node].point;
            if !self.contains(point) {
                result.reached_extract_boundary = true;
                continue;
            }
            result.reached_extract_boundary |= self.bounds.is_some_and(|[w, s, e, n]| {
                (point[0] - w).abs().min((point[0] - e).abs()) < 1e-9
                    || (point[1] - s).abs().min((point[1] - n).abs()) < 1e-9
            });
            let local_context = context.at(distance);
            for &next in &self.adjacent[self.offsets[node]..self.offsets[node + 1]] {
                if next.edge == current.edge.edge
                    && self.transport.nodes[node].connector_id.is_none()
                {
                    continue;
                }
                let mut legality = current
                    .legality
                    .add(self.transport.edges[next.edge].access(&local_context, next.direction));
                let state = self.automaton.advance(current.state, next);
                for &matched in &self.automaton.states[state].matched {
                    let restriction = &self.transport.restrictions[matched];
                    let direction = restriction.edges[0].direction;
                    legality = legality.add(
                        match transport_ir::matches_condition(
                            &restriction.when,
                            &local_context,
                            direction,
                        ) {
                            Some(true) => Access::Denied,
                            Some(false) => Access::Allowed,
                            None => Access::Unknown,
                        },
                    );
                }
                if !context.diagnostic && legality.violations > 0 {
                    continue;
                }
                let key = (next, state);
                let cost = (legality.violations, distance);
                if best.get(&key).is_some_and(|&index| {
                    let label = labels[index];
                    (label.legality.violations, label.distance) <= cost
                }) {
                    continue;
                }
                let label = Label {
                    edge: next,
                    from: self.edge_limit(next).0,
                    state,
                    distance,
                    previous: Some(entry.label),
                    legality,
                };
                let index = labels.len();
                labels.push(label);
                best.insert(key, index);
                heap.push(QueueEntry::new(label, index));
            }
        }
        result
    }

    pub fn route_shape(&self, route: &Route) -> Vec<Coord> {
        let mut shape = Vec::new();
        for part in &route.traversals {
            let geometry = self.transport.edge_shape(part.edge, part.from, part.to);
            for point in geometry {
                if shape.last() != Some(&point) {
                    shape.push(point);
                }
            }
        }
        shape
    }

    pub fn search(
        &self,
        origin: Position,
        restriction_state: Option<usize>,
        targets: &[Position],
        mode: Mode,
        preset: &Preset,
    ) -> SearchOutcome {
        self.one_to_many(
            origin,
            restriction_state.unwrap_or_else(|| self.seed(origin.edge)),
            targets,
            &SearchContext {
                mode,
                zone: None,
                departure: None,
                duration: None,
                chord: 0.0,
                diagnostic: false,
            },
            preset,
        )
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Legality {
    unknown: bool,
    violations: usize,
}

impl Legality {
    fn add(self, access: Access) -> Self {
        Self {
            unknown: self.unknown || access == Access::Unknown,
            violations: self.violations + usize::from(access == Access::Denied),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Label {
    edge: EdgeId,
    from: f64,
    state: usize,
    distance: f64,
    previous: Option<usize>,
    legality: Legality,
}

struct QueueEntry {
    violations: usize,
    distance: f64,
    label: usize,
}

impl QueueEntry {
    fn new(label: Label, index: usize) -> Self {
        Self {
            violations: label.legality.violations,
            distance: label.distance,
            label: index,
        }
    }
}

impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .violations
            .cmp(&self.violations)
            .then(other.distance.total_cmp(&self.distance))
            .then(other.label.cmp(&self.label))
    }
}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for QueueEntry {}

pub(crate) struct SearchContext {
    pub(crate) mode: Mode,
    pub(crate) zone: Option<Tz>,
    pub(crate) departure: Option<f64>,
    pub(crate) duration: Option<f64>,
    pub(crate) chord: f64,
    pub(crate) diagnostic: bool,
}

impl SearchContext {
    pub(crate) fn new(
        mode: Mode,
        zone: Option<Tz>,
        origin: &Observation,
        next: Option<(&Observation, &ObservationLeg)>,
        diagnostic: bool,
    ) -> Self {
        let departure = if next.is_some() {
            origin.departure()
        } else {
            origin.timestamp
        };
        let (duration, chord) = next.map_or((None, 0.0), |(target, _)| {
            (
                departure.zip(target.timestamp).map(|(a, b)| b - a),
                great_circle(origin.point, target.point),
            )
        });
        Self {
            mode,
            zone,
            departure,
            duration,
            chord,
            diagnostic,
        }
    }

    pub(crate) fn at(&self, distance_m: f64) -> TravelContext {
        let instant = self.departure.and_then(|departure| {
            let time = if distance_m == 0.0 {
                departure
            } else {
                // Estimate crossing times at observed mean speed, up to the next sample.
                departure + self.duration? * (distance_m / self.chord.max(0.01)).clamp(0.0, 1.0)
            };
            DateTime::from_timestamp(time.floor() as i64, 0)
        });
        let local_time = instant.zip(self.zone).map(|(utc, zone)| {
            let local = utc.with_timezone(&zone);
            LocalTime {
                weekday: local.weekday().num_days_from_monday() as u8,
                minute: (local.hour() * 60 + local.minute()) as u16,
            }
        });
        TravelContext {
            mode: self.mode,
            local_time,
            purpose: None,
            recognized: None,
        }
    }
}
