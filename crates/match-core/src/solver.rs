use crate::graph::SearchContext;
use crate::{
    BreakReason, InputKind, MatchGraph, Observation, ObservationLeg, ObservationSeq, Position,
    Preset, Route, SearchOutcome, great_circle,
};
use chrono_tz::Tz;
use overture_schema::Coord;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::Arc,
};
use transport_ir::{Direction, EdgeId};

#[derive(Clone, Debug, Default)]
pub struct MatchOptions {
    pub diagnostic_allow_violations: bool,
    pub trace: bool,
    pub timezone: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum MatchStatus {
    #[default]
    Matched,
    EstimatedGap,
    Ambiguous,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct GersInterval {
    pub gers_id: String,
    pub between_start: f64,
    pub between_end: f64,
    pub direction: Direction,
    #[serde(default = "certain")]
    pub confidence: f64,
    #[serde(default)]
    pub status: MatchStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<IntervalLineString>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", rename = "LineString")]
pub struct IntervalLineString {
    pub coordinates: Vec<Coord>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Break {
    /// The index of the observation where continuity failed.
    pub observation: usize,
    pub reason: BreakReason,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Competition {
    pub first_observation: usize,
    pub last_observation: usize,
    pub best_cost: f64,
    pub alternative_cost: f64,
    pub alternative: Vec<GersInterval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_interval_range: Option<[usize; 2]>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SelectedLeg {
    pub observation: usize,
    pub origin: Position,
    pub target: Position,
    pub route: Route,
    pub terms: BTreeMap<String, Cost>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Cost {
    pub raw: f64,
    pub weighted: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Trace {
    pub observations: Vec<Observation>,
    pub candidates: Vec<Vec<CandidateTrace>>,
    /// Candidate projections excluded because access was denied.
    pub access_denied: Vec<Vec<Position>>,
    pub selected: Vec<SelectedLeg>,
    pub alternatives: Vec<Vec<SelectedLeg>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CandidateTrace {
    pub position: Position,
    pub emission: BTreeMap<String, Cost>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MatchResult {
    pub release_id: String,
    #[serde(default)]
    pub geometry: MatchGeometry,
    pub intervals: Vec<GersInterval>,
    #[serde(default)]
    pub breaks: Vec<Break>,
    #[serde(default)]
    pub competitions: Vec<Competition>,
    #[serde(default)]
    pub access_unknown: bool,
    #[serde(default)]
    pub diagnostic_violations: usize,
    #[serde(default)]
    pub expanded: usize,
    #[serde(default)]
    pub searches: usize,
    #[serde(default)]
    pub cache_hits: usize,
    #[serde(default)]
    pub truncated_searches: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<Trace>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", content = "coordinates")]
pub enum MatchGeometry {
    LineString(Vec<Coord>),
    MultiLineString(Vec<Vec<Coord>>),
}

impl Default for MatchGeometry {
    fn default() -> Self {
        Self::MultiLineString(Vec::new())
    }
}

fn certain() -> f64 {
    1.0
}

pub trait EmissionCostTerm {
    fn name(&self) -> &str;
    fn raw(&self, graph: &MatchGraph, observation: &Observation, candidate: &Position) -> f64;
    fn weight(&self) -> f64;
}

pub struct TransitionInput<'a> {
    pub graph: &'a MatchGraph,
    pub origin: &'a Observation,
    pub target: &'a Observation,
    pub leg: &'a ObservationLeg,
    pub route: &'a Route,
    pub route_shape: &'a [Coord],
}

pub trait TransitionCostTerm {
    fn name(&self) -> &str;
    fn raw(&self, input: &TransitionInput<'_>) -> f64;
    fn weight(&self) -> f64;
}

pub struct SolveProblem<'a> {
    pub graph: &'a MatchGraph,
    pub input: &'a ObservationSeq,
    pub preset: &'a Preset,
    pub options: &'a MatchOptions,
    pub emissions: &'a [&'a dyn EmissionCostTerm],
    pub transitions: &'a [&'a dyn TransitionCostTerm],
}

pub trait PathSolver {
    fn solve(&self, problem: SolveProblem<'_>) -> Result<MatchResult, String>;
}

/// A beam width of zero retains all states at each observation.
pub struct Viterbi;

pub fn match_observations(
    graph: &MatchGraph,
    input: &ObservationSeq,
    preset: &Preset,
    options: &MatchOptions,
) -> Result<MatchResult, String> {
    Viterbi.solve(SolveProblem {
        graph,
        input,
        preset,
        options,
        emissions: &[
            &Emission::Distance(preset.emission.distance),
            &Emission::Heading(preset.emission.heading),
        ],
        transitions: &[
            &Transition::Distance(preset.transition.distance_difference),
            &Transition::Shape(preset.transition.segment_shape_diff),
            &Transition::Speed(preset.transition.road_class_speed_fit),
        ],
    })
}

#[derive(Clone, Copy)]
enum Emission {
    Distance(f64),
    Heading(f64),
}

impl EmissionCostTerm for Emission {
    fn name(&self) -> &str {
        match self {
            Self::Distance(_) => "distance",
            Self::Heading(_) => "heading",
        }
    }

    fn raw(&self, graph: &MatchGraph, obs: &Observation, candidate: &Position) -> f64 {
        match self {
            Self::Distance(_) => candidate.distance_m / obs.accuracy_m.unwrap_or(10.0).max(1.0),
            Self::Heading(_) => {
                let Some(observed) = obs
                    .heading_deg
                    .filter(|_| obs.speed_mps.is_none_or(|s| s >= 1.0))
                else {
                    return 0.0;
                };
                let part = &graph.transport.edges[candidate.edge.edge];
                let original = &graph.transport.originals[part.original].line;
                let delta = 2.5 / original.length();
                let start = original.point_at((candidate.fraction - delta).max(part.start));
                let end = original.point_at((candidate.fraction + delta).min(part.end));
                let (from, to) = match candidate.edge.direction {
                    Direction::Forward => (start, end),
                    Direction::Backward => (end, start),
                };
                let bearing = transport_ir::azimuth(from, to);
                1.0 - (observed - bearing).to_radians().cos()
            }
        }
    }

    fn weight(&self) -> f64 {
        match self {
            Self::Distance(w) | Self::Heading(w) => *w,
        }
    }
}

#[derive(Clone, Copy)]
enum Transition {
    Distance(f64),
    Shape(f64),
    Speed(f64),
}

impl TransitionCostTerm for Transition {
    fn name(&self) -> &str {
        match self {
            Self::Distance(_) => "distance_difference",
            Self::Shape(_) => "segment_shape_diff",
            Self::Speed(_) => "road_class_speed_fit",
        }
    }

    fn raw(&self, input: &TransitionInput<'_>) -> f64 {
        match self {
            Self::Distance(_) => (input.route.distance_m
                - great_circle(input.origin.point, input.target.point))
            .abs(),
            Self::Shape(_) if input.leg.gap.is_none() => {
                let shape = &input.leg.shape;
                let route = input.route_shape;
                if route.is_empty() || shape.is_empty() {
                    return 0.0;
                }
                (mean_deviation(shape, route) + mean_deviation(route, shape)) * 0.5
            }
            Self::Shape(_) => 0.0,
            Self::Speed(_) => {
                let Some(speed) = input
                    .origin
                    .speed_mps
                    .zip(input.target.speed_mps)
                    .map(|(a, b)| (a + b) * 0.5)
                    .or_else(|| {
                        let seconds = input.target.timestamp? - input.origin.departure()?;
                        (seconds >= 0.001).then_some(
                            great_circle(input.origin.point, input.target.point) / seconds,
                        )
                    })
                else {
                    return 0.0;
                };
                if input.leg.gap.is_some() || input.route.distance_m <= f64::EPSILON {
                    return 0.0;
                }
                input
                    .route
                    .traversals
                    .iter()
                    .map(|part| {
                        let edge = &input.graph.transport.edges[part.edge.edge];
                        let speed_limit = match edge.attributes.class.as_str() {
                            "motorway" => 28.0,
                            "trunk" => 22.0,
                            "primary" | "secondary" => 17.0,
                            "tertiary" => 14.0,
                            _ => 10.0,
                        };
                        let distance = (part.to - part.from).abs()
                            * input.graph.transport.originals[edge.original].line.length();
                        (speed - speed_limit).max(0.0) * distance
                    })
                    .sum::<f64>()
                    / input.route.distance_m
            }
        }
    }

    fn weight(&self) -> f64 {
        match self {
            Self::Distance(w) | Self::Shape(w) | Self::Speed(w) => *w,
        }
    }
}

/// Sample vertices and segment midpoints, computing metre-scale distances in a
/// local tangent plane. Longitude differences wrap across the date line.
fn mean_deviation(sample: &[Coord], target: &[Coord]) -> f64 {
    let midpoints = sample.windows(2).map(|pair| {
        let delta = (pair[1][0] - pair[0][0] + 180.0).rem_euclid(360.0) - 180.0;
        [
            (pair[0][0] + delta * 0.5 + 180.0).rem_euclid(360.0) - 180.0,
            (pair[0][1] + pair[1][1]) * 0.5,
        ]
    });
    let mut total = 0.0;
    let mut count = 0;
    for point in sample.iter().copied().chain(midpoints) {
        count += 1;
        if target.len() == 1 {
            total += great_circle(point, target[0]);
            continue;
        }
        let scale = 111_195.0 * point[1].to_radians().cos();
        let local = |coord: Coord| {
            [
                ((coord[0] - point[0] + 180.0).rem_euclid(360.0) - 180.0) * scale,
                (coord[1] - point[1]) * 111_195.0,
            ]
        };
        total += target
            .windows(2)
            .map(|pair| {
                let (a, b) = (local(pair[0]), local(pair[1]));
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let squared = dx * dx + dy * dy;
                let fraction = if squared > 0.0 {
                    (-(a[0] * dx + a[1] * dy) / squared).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                (a[0] + dx * fraction).hypot(a[1] + dy * fraction)
            })
            .fold(f64::INFINITY, f64::min);
    }
    total / count as f64
}

#[derive(Clone, Copy)]
struct Label {
    cost: f64,
    signature: usize,
    step: Option<usize>,
}

type Layer = BTreeMap<(usize, usize), Vec<Label>>;

struct Step {
    previous: Option<usize>,
    origin: Position,
    target: Position,
    route: Arc<Route>,
    geometry: Arc<Vec<Coord>>,
    observation: usize,
    terms: Option<Arc<BTreeMap<String, Cost>>>,
}

#[derive(Default)]
struct Signatures {
    last: Vec<(usize, Direction)>,
    ids: HashMap<(usize, usize, Direction), usize>,
}

impl Signatures {
    fn append(&mut self, graph: &MatchGraph, mut prefix: usize, route: &Route) -> usize {
        for traversal in &route.traversals {
            if (traversal.from - traversal.to).abs() <= 1e-12 {
                continue;
            }
            let original = graph.transport.edges[traversal.edge.edge].original;
            let direction = traversal.edge.direction;
            if prefix > 0 && self.last[prefix - 1] == (original, direction) {
                continue;
            }
            prefix = *self
                .ids
                .entry((prefix, original, direction))
                .or_insert_with(|| {
                    self.last.push((original, direction));
                    self.last.len()
                });
        }
        prefix
    }
}

fn keep(labels: &mut Vec<Label>, label: Label) -> bool {
    if let Some(index) = labels
        .iter()
        .position(|existing| existing.signature == label.signature)
    {
        if labels[index].cost <= label.cost {
            return false;
        }
        labels.remove(index);
    }
    if labels.len() == 2 && labels[1].cost <= label.cost {
        return false;
    }
    labels.push(label);
    labels.sort_by(|a, b| a.cost.total_cmp(&b.cost));
    labels.truncate(2);
    true
}

fn trace_cost(
    terms: &mut Option<BTreeMap<String, Cost>>,
    name: &str,
    raw: f64,
    weight: f64,
) -> f64 {
    let weighted = raw * weight;
    if let Some(terms) = terms {
        terms.insert(name.to_string(), Cost { raw, weighted });
    }
    weighted
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct SearchKey {
    origin: (EdgeId, u64),
    restriction_state: usize,
    departure: Option<u64>,
    duration: Option<u64>,
    chord: u64,
    targets: Arc<[(EdgeId, u64)]>,
}

type PositionKey = (EdgeId, u64);

impl SearchKey {
    fn new(
        origin: Position,
        restriction_state: usize,
        context: &SearchContext,
        targets: &Arc<[PositionKey]>,
    ) -> Self {
        Self {
            origin: (origin.edge, origin.fraction.to_bits()),
            restriction_state,
            departure: context.departure.map(f64::to_bits),
            duration: context.duration.map(f64::to_bits),
            chord: context.chord.to_bits(),
            targets: targets.clone(),
        }
    }
}

#[derive(Default)]
struct SearchCache {
    // Graph, travel mode, preset and timezone are fixed for a solve.
    results: HashMap<SearchKey, Arc<SearchOutcome>>,
    order: VecDeque<SearchKey>,
}

impl SearchCache {
    fn insert(&mut self, key: SearchKey, result: Arc<SearchOutcome>) {
        const MAX_ENTRIES: usize = 64;
        const MAX_TRAVERSALS: usize = 1_024;
        if result.truncated
            || result
                .routes
                .iter()
                .flat_map(|routes| routes.values())
                .map(|route| route.traversals.len())
                .sum::<usize>()
                > MAX_TRAVERSALS
        {
            return;
        }
        if self.order.len() == MAX_ENTRIES {
            self.results.remove(&self.order.pop_front().unwrap());
        }
        self.order.push_back(key.clone());
        self.results.insert(key, result);
    }
}

impl PathSolver for Viterbi {
    fn solve(&self, problem: SolveProblem<'_>) -> Result<MatchResult, String> {
        let SolveProblem {
            graph,
            input,
            preset,
            options,
            emissions,
            transitions,
        } = problem;
        preset.validate()?;
        let zone = options
            .timezone
            .as_deref()
            .map(str::parse::<Tz>)
            .transpose()
            .map_err(|_| "timezone must be an IANA name")?;
        let mut output = MatchResult {
            release_id: graph.release_id().to_owned(),
            geometry: MatchGeometry::MultiLineString(Vec::new()),
            intervals: Vec::new(),
            breaks: Vec::new(),
            competitions: Vec::new(),
            access_unknown: false,
            diagnostic_violations: 0,
            expanded: 0,
            searches: 0,
            cache_hits: 0,
            truncated_searches: 0,
            trace: options.trace.then(|| Trace {
                observations: input.points.clone(),
                candidates: Vec::new(),
                access_denied: Vec::new(),
                selected: Vec::new(),
                alternatives: Vec::new(),
            }),
        };
        let mut segments = Vec::new();
        let mut previous = Vec::new();
        let mut layer = Layer::new();
        let mut steps = Vec::new();
        let mut signatures = Signatures::default();
        let mut cache = SearchCache::default();
        for (index, observation) in input.points.iter().enumerate() {
            let context = SearchContext::new(
                input.mode,
                zone,
                observation,
                None,
                options.diagnostic_allow_violations,
            );
            let mut denied = options.trace.then(Vec::new);
            let candidates = graph.candidates(observation, &context, preset, denied.as_mut());
            let emit = |position: &Position| -> (f64, Option<BTreeMap<String, Cost>>) {
                let mut terms = options.trace.then(BTreeMap::new);
                let mut cost = 0.0;
                for term in emissions {
                    if options.trace || term.weight() > 0.0 {
                        let raw = term.raw(graph, observation, position);
                        cost += trace_cost(&mut terms, term.name(), raw, term.weight());
                    }
                }
                (cost, terms)
            };
            let emission_by_candidate: Vec<_> = candidates.iter().map(emit).collect();
            if let Some(trace) = &mut output.trace {
                trace.candidates.push(
                    candidates
                        .iter()
                        .copied()
                        .zip(&emission_by_candidate)
                        .map(|(position, (_, terms))| CandidateTrace {
                            position,
                            emission: terms.clone().unwrap_or_default(),
                        })
                        .collect(),
                );
                trace.access_denied.push(denied.unwrap_or_default());
            }
            let mut next = Layer::new();
            let mut truncated = false;
            let mut boundary = false;
            if !layer.is_empty() && !candidates.is_empty() {
                let origin_observation = &input.points[index - 1];
                let leg = &input.legs[index - 1];
                let context = SearchContext::new(
                    input.mode,
                    zone,
                    origin_observation,
                    Some((observation, leg)),
                    options.diagnostic_allow_violations,
                );
                let target_keys: Arc<[PositionKey]> = candidates
                    .iter()
                    .map(|target| (target.edge, target.fraction.to_bits()))
                    .collect();
                for ((candidate_index, state), labels) in &layer {
                    let origin = previous[*candidate_index];
                    let key = SearchKey::new(origin, *state, &context, &target_keys);
                    // Both histories that reach this state share a single search.
                    let search = if let Some(search) = cache.results.get(&key) {
                        output.cache_hits += 1;
                        search.clone()
                    } else {
                        let search = Arc::new(graph.one_to_many(
                            origin,
                            *state,
                            &candidates,
                            &context,
                            preset,
                        ));
                        output.expanded += search.expanded;
                        cache.insert(key, search.clone());
                        search
                    };
                    output.searches += 1;
                    output.truncated_searches += usize::from(search.truncated);
                    truncated |= search.truncated;
                    boundary |= search.reached_extract_boundary;
                    for (candidate, routes) in search.routes.iter().enumerate() {
                        let target = candidates[candidate];
                        let (emission, terms) = &emission_by_candidate[candidate];
                        for (&restriction_state, route) in routes {
                            let geometry = graph.route_shape(route);
                            let term_input = TransitionInput {
                                graph,
                                origin: origin_observation,
                                target: observation,
                                leg,
                                route,
                                route_shape: &geometry,
                            };
                            let mut terms = terms.clone();
                            let mut transition = 0.0;
                            for term in transitions {
                                if options.trace || term.weight() > 0.0 {
                                    if input.kind == InputKind::Geometry
                                        && term.name() == "road_class_speed_fit"
                                    {
                                        continue;
                                    }
                                    let raw = term.raw(&term_input);
                                    transition +=
                                        trace_cost(&mut terms, term.name(), raw, term.weight());
                                }
                            }
                            const VIOLATION_COST: f64 = 10_000.0;
                            let cost =
                                emission + transition + route.violations as f64 * VIOLATION_COST;
                            if !cost.is_finite() {
                                return Err("cost terms must produce finite scores".into());
                            }
                            let mut step_data = None;
                            let target_labels =
                                next.entry((candidate, restriction_state)).or_default();
                            for label in labels {
                                let signature = signatures.append(graph, label.signature, route);
                                let new_label = Label {
                                    cost: label.cost + cost,
                                    signature,
                                    step: Some(steps.len()),
                                };
                                if keep(target_labels, new_label) {
                                    let (route, geometry, terms) =
                                        step_data.get_or_insert_with(|| {
                                            (
                                                Arc::new(route.clone()),
                                                Arc::new(geometry.clone()),
                                                terms.take().map(Arc::new),
                                            )
                                        });
                                    steps.push(Step {
                                        previous: label.step,
                                        origin,
                                        target,
                                        route: route.clone(),
                                        geometry: geometry.clone(),
                                        observation: index,
                                        terms: terms.clone(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            if next.is_empty() {
                if !layer.is_empty() {
                    finalize(
                        graph,
                        input,
                        preset,
                        &layer,
                        &steps,
                        &mut output,
                        &mut segments,
                    );
                    steps.clear();
                    signatures = Signatures::default();
                }
                let reason = if !graph.contains(observation.point) {
                    Some(BreakReason::OutOfExtractBounds)
                } else if candidates.is_empty() {
                    Some(BreakReason::NoCandidate)
                } else if !layer.is_empty() {
                    Some(if truncated {
                        BreakReason::SearchBudgetExceeded
                    } else if boundary {
                        BreakReason::OutOfExtractBounds
                    } else {
                        BreakReason::Unreachable
                    })
                } else {
                    None
                };
                if let Some(reason) = reason {
                    output.breaks.push(Break {
                        observation: index,
                        reason,
                    });
                }
                for (i, candidate) in candidates.iter().enumerate() {
                    let cost = emission_by_candidate[i].0;
                    if !cost.is_finite() {
                        return Err("cost terms must produce finite scores".into());
                    }
                    next.insert(
                        (i, graph.seed(candidate.edge)),
                        vec![Label {
                            cost,
                            signature: 0,
                            step: None,
                        }],
                    );
                }
            }
            if preset.beam_width != 0 && next.len() > preset.beam_width {
                let mut ordered: Vec<_> = next
                    .iter()
                    .map(|(key, labels)| (*key, labels[0].cost))
                    .collect();
                ordered.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
                let selected: BTreeSet<_> = ordered
                    .iter()
                    .take(preset.beam_width)
                    .map(|(key, _)| *key)
                    .collect();
                next.retain(|key, _| selected.contains(key));
            }
            layer = next;
            previous = candidates;
        }
        finalize(
            graph,
            input,
            preset,
            &layer,
            &steps,
            &mut output,
            &mut segments,
        );
        output.geometry = if output.breaks.is_empty() && segments.len() == 1 {
            MatchGeometry::LineString(segments.pop().unwrap())
        } else {
            MatchGeometry::MultiLineString(segments)
        };
        Ok(output)
    }
}

fn traceback(steps: &[Step], mut tail: Option<usize>) -> Vec<&Step> {
    let mut path = Vec::new();
    while let Some(index) = tail {
        let step = &steps[index];
        path.push(step);
        tail = step.previous;
    }
    path.reverse();
    path
}

fn finalize(
    graph: &MatchGraph,
    input: &ObservationSeq,
    preset: &Preset,
    layer: &Layer,
    steps: &[Step],
    output: &mut MatchResult,
    segments: &mut Vec<Vec<Coord>>,
) {
    let mut labels: Vec<_> = layer
        .values()
        .flatten()
        .copied()
        .filter(|label| label.step.is_some())
        .collect();
    labels.sort_by(|a, b| {
        a.cost
            .total_cmp(&b.cost)
            .then(a.signature.cmp(&b.signature))
    });
    let Some(best) = labels.first() else { return };
    let path = traceback(steps, best.step);
    let alternative = labels
        .iter()
        .find(|label| label.signature != best.signature);
    let margin = alternative.map_or(f64::INFINITY, |alternative| alternative.cost - best.cost);
    let confidence = 1.0 - (-margin).exp();
    let competing_path = alternative.map(|other| traceback(steps, other.step));
    let ambiguous = competing_path
        .as_ref()
        .filter(|_| margin < preset.ambiguity_margin);
    let differs = |index: usize| {
        ambiguous.is_some_and(|other| {
            route_identity(graph, &path[index].route) != route_identity(graph, &other[index].route)
        })
    };
    let status = |step: &Step, differs: bool| {
        if step.origin.projection_ambiguous || step.target.projection_ambiguous || differs {
            MatchStatus::Ambiguous
        } else if input.legs[step.observation - 1].gap.is_some() {
            MatchStatus::EstimatedGap
        } else {
            MatchStatus::Matched
        }
    };
    let first_interval = output.intervals.len();

    let mut geometry = Vec::new();
    let mut intervals = Vec::new();
    for (index, step) in path.iter().enumerate() {
        let status = status(step, differs(index));
        append_intervals(
            graph,
            &step.route,
            &mut intervals,
            status,
            if status == MatchStatus::Ambiguous {
                0.0
            } else {
                confidence
            },
        );
        for &point in step.geometry.iter() {
            if geometry.last() != Some(&point) {
                geometry.push(point)
            }
        }
        output.access_unknown |= step.route.access_unknown;
        output.diagnostic_violations += step.route.violations;
        if let Some(trace) = &mut output.trace {
            trace.selected.push(selected_leg(step));
        }
    }
    output.intervals.extend(intervals);
    if let Some((other, competing_path)) = alternative
        .zip(competing_path.as_ref())
        .filter(|_| ambiguous.is_some() || output.trace.is_some())
    {
        let mut intervals = Vec::new();
        for (index, step) in competing_path.iter().enumerate() {
            append_intervals(
                graph,
                &step.route,
                &mut intervals,
                status(step, differs(index)),
                confidence,
            );
        }
        if let Some(trace) = &mut output.trace {
            trace.alternatives.push(
                competing_path
                    .iter()
                    .map(|step| selected_leg(step))
                    .collect(),
            );
        }
        output.competitions.push(Competition {
            first_observation: path[0].observation - 1,
            last_observation: path.last().unwrap().observation,
            best_cost: best.cost,
            alternative_cost: other.cost,
            alternative: intervals,
            best_interval_range: Some([first_interval, output.intervals.len()]),
        });
    }

    if geometry.len() >= 2 {
        segments.push(geometry);
    }
}

fn selected_leg(step: &Step) -> SelectedLeg {
    SelectedLeg {
        observation: step.observation,
        origin: step.origin,
        target: step.target,
        route: (*step.route).clone(),
        terms: step
            .terms
            .as_ref()
            .map_or_else(BTreeMap::new, |terms| (**terms).clone()),
    }
}

fn route_identity(graph: &MatchGraph, route: &Route) -> Vec<(usize, Direction)> {
    let mut ids = Vec::new();
    for part in &route.traversals {
        let key = (
            graph.transport.edges[part.edge.edge].original,
            part.edge.direction,
        );
        if (part.from - part.to).abs() > 1e-12 && ids.last() != Some(&key) {
            ids.push(key);
        }
    }
    ids
}

fn append_intervals(
    graph: &MatchGraph,
    route: &Route,
    intervals: &mut Vec<GersInterval>,
    status: MatchStatus,
    confidence: f64,
) {
    for part in &route.traversals {
        if (part.from - part.to).abs() <= 1e-12 {
            continue;
        }
        let original = &graph.transport.originals[graph.transport.edges[part.edge.edge].original];
        let (between_start, between_end) = (part.from.min(part.to), part.from.max(part.to));
        let points = graph.transport.edge_shape(part.edge, part.from, part.to);
        if let Some(last) = intervals.last_mut() {
            let adjacent = match part.edge.direction {
                Direction::Forward => (last.between_end - between_start).abs(),
                Direction::Backward => (last.between_start - between_end).abs(),
            };
            if last.gers_id == original.gers_id
                && last.direction == part.edge.direction
                && last.status == status
                && adjacent <= 1e-9
            {
                last.between_start = last.between_start.min(between_start);
                last.between_end = last.between_end.max(between_end);
                last.confidence = last.confidence.min(confidence);
                if let Some(IntervalLineString { coordinates }) = &mut last.geometry {
                    let skip = usize::from(coordinates.last() == points.first());
                    coordinates.extend(points.into_iter().skip(skip));
                }
                continue;
            }
        }
        intervals.push(GersInterval {
            gers_id: original.gers_id.clone(),
            between_start,
            between_end,
            direction: part.edge.direction,
            status,
            confidence,
            geometry: Some(IntervalLineString {
                coordinates: points,
            }),
        });
    }
}
