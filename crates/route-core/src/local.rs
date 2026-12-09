use crate::{
    Metric, RouteError, RouteMode, RoutePiece, RouteRequest, RouteResult, RouteStrategy,
    tile_graph::{NodeKey, TileEdge, TileGraph},
};
use match_core::MatchGraph;
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap, HashSet},
    num::NonZeroUsize,
};
use transport_ir::{Coord, EdgeId, TravelContext, great_circle_distance};

const SNAP_RADII_M: [f64; 4] = [20.0, 75.0, 300.0, 500.0];
const SNAP_TIE_M: f64 = 0.25;
const DIRECT_PUBLIC_SNAP_M: f64 = 10.0;
const MOTORWAY_SNAP_M: f64 = 20.0;
const PUBLIC_BAND_M: f64 = 35.0;
const ZERO_STEP_MAX_SEPARATION_M: f64 = 25.0;
const SNAP_GROUP_LIMIT: usize = 8;
const SNAP_APPROACH_SPEED_KMH: f64 = 4.8;
const CONNECTOR_LIMIT: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    Origin,
    Destination,
}

#[derive(Debug, Clone)]
pub struct LocalConnection {
    pub node: u32,
    pub cost: f64,
    pub piece: RoutePiece,
}

#[derive(Clone, Copy)]
struct Snap {
    edge: TileEdge,
    fraction: f64,
    point: Coord,
    distance_m: f64,
}

#[derive(Clone, Copy)]
struct Step {
    edge: TileEdge,
    from: f64,
    to: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Arrival {
    Node(NodeKey),
    Edge(TileEdge),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct State {
    arrival: Arrival,
    turn: usize,
}

#[derive(Debug, Default, Clone, Copy)]
struct Cost {
    value: f64,
    access_unknown: bool,
}

impl Cost {
    fn cheaper_than(self, other: Self) -> bool {
        self.value
            .total_cmp(&other.value)
            .then(self.access_unknown.cmp(&other.access_unknown))
            .is_lt()
    }
}

type LabelId = NonZeroUsize;

#[derive(Clone, Copy)]
struct Label {
    state: State,
    cost: Cost,
    parent: Option<LabelId>,
    settled: bool,
}

struct BestLabels {
    edges: Vec<Vec<Option<LabelId>>>,
    special: HashMap<State, LabelId>,
}

impl BestLabels {
    fn edge_index(state: State) -> Option<(usize, usize)> {
        if let Arrival::Edge(edge) = state.arrival
            && state.turn == 0
        {
            Some((edge.tile, edge.id.edge * 2 + edge.id.direction as usize))
        } else {
            None
        }
    }

    fn get(&self, state: State) -> Option<LabelId> {
        if let Some((tile, edge)) = Self::edge_index(state) {
            self.edges[tile][edge]
        } else {
            self.special.get(&state).copied()
        }
    }

    fn insert(&mut self, state: State, label: LabelId) {
        if let Some((tile, edge)) = Self::edge_index(state) {
            self.edges[tile][edge] = Some(label);
        } else {
            self.special.insert(state, label);
        }
    }
}

#[derive(Clone, Copy)]
struct QueueEntry {
    score: f64,
    index: LabelId,
}

impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then(other.index.cmp(&self.index))
    }
}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for QueueEntry {}

struct Search<'a> {
    graph: TileGraph<'a>,
    context: TravelContext,
    metric: Metric,
    mode: RouteMode,
    side: Endpoint,
    goals: Vec<Coord>,
    chord_scale: f64,
    labels: Vec<Label>,
    best: BestLabels,
    first_steps: HashMap<LabelId, Step>,
    queue: BinaryHeap<QueueEntry>,
}

impl<'a> Search<'a> {
    fn new(
        first: &'a MatchGraph,
        second: Option<&'a MatchGraph>,
        request: &RouteRequest,
        side: Endpoint,
    ) -> Result<Self, RouteError> {
        let graph = TileGraph::new(first, second, side == Endpoint::Destination)?;
        let best = BestLabels {
            edges: graph
                .tiles
                .iter()
                .map(|tile| vec![None; tile.transport().edges.len() * 2])
                .collect(),
            special: HashMap::new(),
        };
        Ok(Self {
            graph,
            context: request.context()?,
            metric: request.metric,
            mode: request.mode,
            side,
            goals: Vec::new(),
            chord_scale: 1.0,
            labels: Vec::new(),
            best,
            first_steps: HashMap::new(),
            queue: BinaryHeap::new(),
        })
    }

    fn is_public_surface(&self, class: &str) -> bool {
        match self.mode {
            RouteMode::Car => {
                !matches!(class, "service" | "track" | "living_street" | "motorway")
            }
            RouteMode::Bicycle | RouteMode::Foot => !matches!(class, "service" | "track"),
        }
    }

    fn approach_cost(&self, distance_m: f64) -> f64 {
        if distance_m <= SNAP_TIE_M {
            0.0
        } else {
            let effective_m = distance_m * (1.0 + distance_m / 50.0);
            match self.metric {
                Metric::Fastest => effective_m * 3.6 / SNAP_APPROACH_SPEED_KMH,
                Metric::Shortest => effective_m,
            }
        }
    }

    fn snaps(&self, point: Coord) -> Result<Vec<Snap>, RouteError> {
        for radius in SNAP_RADII_M {
            let candidates = self.snaps_in_radius(point, radius);
            if candidates.is_empty() {
                continue;
            }
            let closest_any = candidates[0].0.distance_m;
            if radius == SNAP_RADII_M[0]
                && closest_any <= DIRECT_PUBLIC_SNAP_M
                && candidates
                    .iter()
                    .take_while(|(snap, _, _)| snap.distance_m <= closest_any + SNAP_TIE_M)
                    .any(|&(_, is_public, _)| is_public)
            {
                return Ok(candidates
                    .into_iter()
                    .take_while(|(snap, _, _)| snap.distance_m <= closest_any + SNAP_TIE_M)
                    .map(|(snap, _, _)| snap)
                    .collect());
            }

            let closest_public = candidates
                .iter()
                .find(|&&(_, is_public, _)| is_public)
                .map(|(snap, _, _)| snap.distance_m);
            let is_last = Some(&radius) == SNAP_RADII_M.last();
            if !is_last && closest_public.is_none_or(|distance| distance + SNAP_TIE_M > radius) {
                continue;
            }

            let max_distance = closest_public.map(|d| d + PUBLIC_BAND_M);
            let has_non_motorway = candidates.iter().any(|&(snap, _, is_motorway)| {
                !is_motorway && max_distance.is_none_or(|limit| snap.distance_m <= limit)
            });
            let filtered: Vec<_> = candidates
                .into_iter()
                .filter(|&(snap, _, is_motorway)| {
                    max_distance.is_none_or(|limit| snap.distance_m <= limit)
                        && (!has_non_motorway || !is_motorway || snap.distance_m <= MOTORWAY_SNAP_M)
                })
                .collect();

            let take_group = |want_public: bool| {
                let mut kept = Vec::new();
                let mut cutoff = None;
                for &(snap, is_public, _) in &filtered {
                    if is_public != want_public {
                        continue;
                    }
                    if kept.len() < SNAP_GROUP_LIMIT {
                        kept.push(snap);
                        if kept.len() == SNAP_GROUP_LIMIT {
                            cutoff = Some(snap.distance_m + SNAP_TIE_M);
                        }
                    } else if cutoff.is_some_and(|limit| snap.distance_m <= limit) {
                        kept.push(snap);
                    } else {
                        break;
                    }
                }
                kept
            };

            let mut selected = take_group(true);
            selected.extend(take_group(false));
            selected.sort_by(|a, b| {
                a.distance_m
                    .total_cmp(&b.distance_m)
                    .then((a.edge.tile, a.edge.id).cmp(&(b.edge.tile, b.edge.id)))
            });
            if !selected.is_empty() {
                return Ok(selected);
            }
        }
        Err(RouteError::NoCandidate)
    }

    fn snaps_in_radius(&self, point: Coord, radius: f64) -> Vec<(Snap, bool, bool)> {
        let mut by_original =
            HashMap::<(usize, usize, transport_ir::Direction), (Snap, bool, bool)>::new();
        for (tile, graph) in self.graph.tiles.iter().enumerate() {
            let transport = graph.transport();
            for edge in graph.nearby_edges(point, radius) {
                let part = &transport.edges[edge];
                let class = part.attributes.class.as_str();
                let is_public = self.is_public_surface(class);
                let is_motorway = class == "motorway";
                let line = &transport.originals[part.original].line;
                for projection in line.project_range(point, part.start, part.end) {
                    if projection.distance > radius {
                        break;
                    }
                    if !graph.contains(projection.point) {
                        continue;
                    }
                    let fraction = if (projection.fraction - part.start) * line.length() < 0.001 {
                        part.start
                    } else if (part.end - projection.fraction) * line.length() < 0.001 {
                        part.end
                    } else {
                        projection.fraction
                    };
                    for direction in transport_ir::Direction::BOTH {
                        if part
                            .route_cost(&self.context, direction, 0.0, false)
                            .is_none()
                        {
                            continue;
                        }
                        let candidate = Snap {
                            edge: TileEdge {
                                tile,
                                id: EdgeId { edge, direction },
                            },
                            fraction,
                            point: projection.point,
                            distance_m: projection.distance,
                        };
                        let key = (tile, part.original, direction);
                        let replace = by_original.get(&key).is_none_or(|(existing, _, _)| {
                            candidate
                                .distance_m
                                .total_cmp(&existing.distance_m)
                                .then(candidate.edge.id.cmp(&existing.edge.id))
                                .is_lt()
                        });
                        if replace {
                            by_original.insert(key, (candidate, is_public, is_motorway));
                        }
                    }
                }
            }
        }
        let mut candidates: Vec<_> = by_original.into_values().collect();
        candidates.sort_by(|(a, _, _), (b, _, _)| {
            a.distance_m
                .total_cmp(&b.distance_m)
                .then((a.edge.tile, a.edge.id).cmp(&(b.edge.tile, b.edge.id)))
        });
        candidates
    }

    fn snap_node(&self, snap: Snap) -> Option<NodeKey> {
        let (start, end) = self.graph.fractions(snap.edge);
        let nodes = self.graph.ends(snap.edge);
        if snap.fraction == start {
            Some(nodes.0)
        } else if snap.fraction == end {
            Some(nodes.1)
        } else {
            None
        }
    }

    fn seed(&mut self, snaps: &[Snap]) {
        for &snap in snaps {
            let approach = self.approach_cost(snap.distance_m);
            if let Some(node) = self.snap_node(snap) {
                self.push(
                    State {
                        arrival: Arrival::Node(node),
                        turn: 0,
                    },
                    Cost {
                        value: approach,
                        access_unknown: false,
                    },
                    None,
                );
                continue;
            }
            let (start, end) = self.graph.fractions(snap.edge);
            let (from, to) = match self.side {
                Endpoint::Origin => (snap.fraction, end),
                Endpoint::Destination => (start, snap.fraction),
            };
            let step = Step {
                edge: snap.edge,
                from,
                to,
            };
            if let Some((turn, mut cost)) = self.cross(None, step) {
                cost.value += approach;
                if let Some(index) = self.push(
                    State {
                        arrival: Arrival::Edge(step.edge),
                        turn,
                    },
                    cost,
                    None,
                ) {
                    self.first_steps.insert(index, step);
                }
            }
        }
    }

    fn cross(&self, current: Option<Label>, step: Step) -> Option<(usize, Cost)> {
        let edge = self.graph.edge(step.edge);
        let (turn, turn_unknown) = self.graph.advance(
            current.map_or(0, |label| label.state.turn),
            step.edge,
            &self.context,
        )?;
        let mut cost = edge.route_cost(
            &self.context,
            step.edge.id.direction,
            self.step_length(step),
            false,
        )?;
        let previous_cost = current.map_or_else(Cost::default, |label| label.cost);

        let previous = current.and_then(|label| match label.state.arrival {
            Arrival::Edge(id) => Some(self.graph.edge(id)),
            Arrival::Node(_) => None,
        });
        let changed_class =
            previous.is_none_or(|previous| previous.attributes.class != edge.attributes.class);
        // Both searches count each local-road class run once. In reverse,
        // the first partial road also has an entry from the backbone side.
        if changed_class && (current.is_some() || self.side == Endpoint::Destination) {
            cost.penalty_s = edge.route_entry_penalty(self.context.mode);
        }
        Some((
            turn,
            Cost {
                value: previous_cost.value + cost.value(self.metric),
                access_unknown: previous_cost.access_unknown || cost.access_unknown || turn_unknown,
            },
        ))
    }

    fn step_length(&self, step: Step) -> f64 {
        let edge = self.graph.edge(step.edge);
        let original = &self.graph.transport(step.edge.tile).originals[edge.original];
        original.line.length() * (step.to - step.from).abs()
    }

    fn heuristic(&self, node: NodeKey) -> f64 {
        let Some(distance_m) = self
            .goals
            .iter()
            .map(|&goal| great_circle_distance(self.graph.point(node), goal) * self.chord_scale)
            .reduce(f64::min)
        else {
            return 0.0;
        };
        match self.metric {
            Metric::Fastest => distance_m * 3.6 / self.mode.max_speed_kmh(),
            Metric::Shortest => distance_m,
        }
    }

    fn label(&self, id: LabelId) -> Label {
        self.labels[id.get() - 1]
    }

    fn node(&self, state: State) -> NodeKey {
        match state.arrival {
            Arrival::Node(node) => node,
            Arrival::Edge(edge) => {
                let (start, end) = self.graph.ends(edge);
                match self.side {
                    Endpoint::Origin => end,
                    Endpoint::Destination => start,
                }
            }
        }
    }

    fn push(&mut self, state: State, cost: Cost, parent: Option<LabelId>) -> Option<LabelId> {
        let node = self.node(state);
        if !self.graph.contains(node) {
            return None;
        }
        let label = Label {
            state,
            cost,
            parent,
            settled: false,
        };
        let previous = self.best.get(state);
        if previous.is_some_and(|id| !cost.cheaper_than(self.label(id).cost)) {
            return None;
        }
        // Only a settled label can be the predecessor of another path. Reuse
        // unsettled slots so a large search retains one path per active state.
        let index = if let Some(id) = previous.filter(|&id| !self.label(id).settled) {
            self.labels[id.get() - 1] = label;
            id
        } else {
            self.labels.push(label);
            let id = LabelId::new(self.labels.len()).unwrap();
            self.best.insert(state, id);
            id
        };
        let score = cost.value + self.heuristic(node);
        self.queue.push(QueueEntry { score, index });
        Some(index)
    }

    fn pop(&mut self) -> Option<QueueEntry> {
        while let Some(entry) = self.queue.pop() {
            let label = &mut self.labels[entry.index.get() - 1];
            if !label.settled {
                label.settled = true;
                return Some(entry);
            }
        }
        None
    }

    fn can_turn(&self, label: Label, edge: TileEdge) -> bool {
        match label.state.arrival {
            Arrival::Node(_) => true,
            Arrival::Edge(incoming) => {
                self.graph.symbol(incoming).edge != self.graph.symbol(edge).edge
            }
        }
    }

    fn full_step(&self, edge: TileEdge) -> Step {
        let (from, to) = self.graph.fractions(edge);
        Step { edge, from, to }
    }

    fn expand(&mut self, index: LabelId) {
        let label = self.label(index);
        let edges: Vec<_> = self.graph.outgoing(self.node(label.state)).collect();
        for edge in edges {
            let edge = match self.side {
                Endpoint::Origin => edge,
                Endpoint::Destination => edge.reversed(),
            };
            if self.can_turn(label, edge)
                && let Some((turn, cost)) = self.cross(Some(label), self.full_step(edge))
            {
                self.push(
                    State {
                        arrival: Arrival::Edge(edge),
                        turn,
                    },
                    cost,
                    Some(index),
                );
            }
        }
    }

    fn steps(&self, mut index: Option<LabelId>, terminal: Option<Step>) -> Vec<Step> {
        let mut steps = Vec::new();
        steps.extend(terminal);
        while let Some(current) = index {
            let label = self.label(current);
            if let Arrival::Edge(edge) = label.state.arrival {
                let step = if label.parent.is_none() {
                    self.first_steps[&current]
                } else {
                    self.full_step(edge)
                };
                steps.push(step);
            }
            index = label.parent;
        }
        if self.side == Endpoint::Origin {
            steps.reverse();
        }
        steps
    }

    fn piece(&self, steps: &[Step], cost: Cost, zero_point: Coord) -> RoutePiece {
        let mut piece = RoutePiece {
            access_unknown: cost.access_unknown,
            ..RoutePiece::default()
        };
        for &step in steps {
            let Step { edge, from, to } = step;
            let distance = self.step_length(step);
            let cost = self
                .graph
                .edge(edge)
                .route_cost(&self.context, edge.id.direction, distance, false)
                .expect("the selected path uses only traversable edges");
            piece.distance_m += cost.distance_m;
            piece.duration_s += cost.duration_s;
            let transport = self.graph.transport(edge.tile);
            for point in transport.edge_shape(edge.id, from, to) {
                piece.push_point(point);
            }
            if from != to {
                piece.push_interval(transport.gers_interval(edge.id, from, to));
                if let Some(name) = transport.edges[edge.id.edge]
                    .attributes
                    .names
                    .as_ref()
                    .and_then(|names| names.primary.as_ref())
                {
                    piece.push_road(name.clone());
                }
            }
        }
        if piece.shape.is_empty() {
            piece.shape.push(zero_point);
        }
        piece
    }
}

#[derive(Clone, Copy)]
struct Goal {
    cost: Cost,
    previous: Option<LabelId>,
    terminal: Option<Step>,
    point: Coord,
}

fn update_goal(best: &mut Option<Goal>, candidate: Goal) {
    if best.is_none_or(|goal| candidate.cost.cheaper_than(goal.cost)) {
        *best = Some(candidate);
    }
}

pub fn route_tiles(
    first: &MatchGraph,
    second: Option<&MatchGraph>,
    request: &RouteRequest,
) -> Result<RouteResult, RouteError> {
    let mut search = Search::new(first, second, request, Endpoint::Origin)?;
    let origins = search.snaps(request.origin)?;
    let destinations = search.snaps(request.destination)?;
    search.chord_scale = search.graph.chord_scale();
    let mut targets = HashMap::<_, Vec<_>>::new();
    for &target in &destinations {
        let node = search.snap_node(target);
        let point = node.map_or(target.point, |node| search.graph.point(node));
        if !search.goals.contains(&point) {
            search.goals.push(point);
        }
        let start = node.unwrap_or_else(|| search.graph.ends(target.edge).0);
        if node.is_none() {
            let chord = great_circle_distance(search.graph.point(start), point);
            if chord > 0.0 {
                let edge = search.graph.edge(target.edge);
                let length = search.graph.transport(target.edge.tile).originals[edge.original]
                    .line
                    .length();
                let fraction = (target.fraction - search.graph.fractions(target.edge).0).abs();
                search.chord_scale = search.chord_scale.min(length * fraction / chord);
            }
        }
        targets
            .entry(start)
            .or_default()
            .push((target, node.is_some()));
    }

    let endpoint_separation = great_circle_distance(request.origin, request.destination);
    let mut best = None;
    for &origin in &origins {
        for &target in &destinations {
            if search.graph.symbol(origin.edge) != search.graph.symbol(target.edge) {
                continue;
            }
            let (_, limit) = search.graph.fractions(origin.edge);
            if !(origin.fraction.min(limit)..=origin.fraction.max(limit)).contains(&target.fraction)
            {
                continue;
            }
            if origin.fraction == target.fraction
                && endpoint_separation > ZERO_STEP_MAX_SEPARATION_M
                && (origin.distance_m > DIRECT_PUBLIC_SNAP_M
                    || target.distance_m > DIRECT_PUBLIC_SNAP_M)
            {
                continue;
            }
            let step = Step {
                edge: origin.edge,
                from: origin.fraction,
                to: target.fraction,
            };
            if let Some((_, mut cost)) = search.cross(None, step) {
                if request.metric == Metric::Fastest
                    && step.from != step.to
                    && search.snap_node(origin).is_some()
                {
                    cost.value += search
                        .graph
                        .edge(step.edge)
                        .route_entry_penalty(search.context.mode);
                }
                cost.value += search.approach_cost(origin.distance_m)
                    + search.approach_cost(target.distance_m);
                update_goal(
                    &mut best,
                    Goal {
                        cost,
                        previous: None,
                        terminal: Some(step),
                        point: origin.point,
                    },
                );
            }
        }
    }
    search.seed(&origins);
    while let Some(entry) = search.pop() {
        if best.is_some_and(|goal| entry.score > goal.cost.value) {
            break;
        }
        let label = search.label(entry.index);
        let node = search.node(label.state);
        if let Some(options) = targets.get(&node) {
            for &(target, at_node) in options {
                let (mut cost, terminal) = if at_node {
                    (label.cost, None)
                } else {
                    let step = Step {
                        edge: target.edge,
                        from: search.graph.fractions(target.edge).0,
                        to: target.fraction,
                    };
                    if !search.can_turn(label, step.edge) {
                        continue;
                    }
                    let Some((_, cost)) = search.cross(Some(label), step) else {
                        continue;
                    };
                    (cost, Some(step))
                };
                cost.value += search.approach_cost(target.distance_m);
                update_goal(
                    &mut best,
                    Goal {
                        cost,
                        previous: Some(entry.index),
                        terminal,
                        point: search.graph.point(node),
                    },
                );
            }
        }
        search.expand(entry.index);
    }
    let best = best.ok_or(RouteError::Unreachable)?;
    let steps = search.steps(best.previous, best.terminal);
    let strategy = if second.is_some() {
        RouteStrategy::AdjacentTiles
    } else {
        RouteStrategy::SingleTile
    };
    Ok(search
        .piece(&steps, best.cost, best.point)
        .result(request, strategy))
}

pub fn local_connections(
    graph: &MatchGraph,
    connector: impl Fn(&str) -> Option<u32>,
    request: &RouteRequest,
    endpoint: Endpoint,
) -> Result<Vec<LocalConnection>, RouteError> {
    let mut search = Search::new(graph, None, request, endpoint)?;
    let point = match endpoint {
        Endpoint::Origin => request.origin,
        Endpoint::Destination => request.destination,
    };
    let snaps = search.snaps(point)?;
    search.seed(&snaps);
    let pending = search.graph.portal_restrictions(&search.context);
    let mut connections = Vec::new();
    let mut visited = HashSet::new();
    while let Some(entry) = search.pop() {
        let label = search.label(entry.index);
        let local_node = search.node(label.state);
        if let Some(access_unknown) = search.graph.can_join_backbone(label.state.turn, &pending)
            && let Some(node) = search.graph.connector(local_node).and_then(&connector)
            && visited.insert(node)
        {
            let steps = search.steps(Some(entry.index), None);
            let mut cost = label.cost;
            cost.access_unknown |= access_unknown;
            let piece = search.piece(&steps, cost, search.graph.point(local_node));
            connections.push(LocalConnection {
                node,
                cost: label.cost.value,
                piece,
            });
            if connections.len() == CONNECTOR_LIMIT {
                break;
            }
        }
        search.expand(entry.index);
    }
    if connections.is_empty() {
        return Err(RouteError::Unreachable);
    }
    Ok(connections)
}
