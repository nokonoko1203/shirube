use super::{ArcDetail, Backbone, BackboneError, INVALID_INDEX};
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
};
use transport_ir::Metric;

#[derive(Debug)]
pub struct BackbonePath {
    pub start: usize,
    pub end: usize,
    pub(super) arcs: Vec<u32>,
}

#[derive(Clone, Copy, Debug)]
struct QueueEntry {
    node: u32,
    priority: f64,
    cost: f64,
}

impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for QueueEntry {}
impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .priority
            .total_cmp(&self.priority)
            .then(other.node.cmp(&self.node))
    }
}

type Anchor = (u32, f64);

#[derive(Clone, Copy)]
enum Previous {
    Arc(u32),
    Anchor(u32),
}

#[derive(Clone, Copy)]
struct Label {
    cost: f64,
    previous: Previous,
}

#[derive(Default)]
struct Frontier {
    labels: HashMap<u32, Label>,
    heap: BinaryHeap<QueueEntry>,
}

impl Frontier {
    fn lower_bound(&mut self) -> f64 {
        while let Some(top) = self.heap.peek() {
            if self.labels[&top.node].cost == top.cost {
                return top.priority;
            }
            self.heap.pop();
        }
        f64::INFINITY
    }

    fn update(&mut self, node: u32, label: Label, potential: f64) -> bool {
        if self
            .labels
            .get(&node)
            .is_some_and(|existing| label.cost >= existing.cost)
        {
            return false;
        }
        self.labels.insert(node, label);
        self.heap.push(QueueEntry {
            node,
            priority: label.cost + potential,
            cost: label.cost,
        });
        true
    }
}

struct Bounds {
    min: [i32; 2],
    max: [i32; 2],
}

impl Bounds {
    fn new(points: impl Iterator<Item = [i32; 2]>) -> Self {
        let mut bounds = Self {
            min: [i32::MAX; 2],
            max: [i32::MIN; 2],
        };
        for point in points {
            for (axis, coord) in point.into_iter().enumerate() {
                bounds.min[axis] = bounds.min[axis].min(coord);
                bounds.max[axis] = bounds.max[axis].max(coord);
            }
        }
        bounds
    }

    fn distance(&self, point: [i32; 2]) -> f64 {
        let distance = |axis| {
            (f64::from(self.min[axis]) - f64::from(point[axis]))
                .max(f64::from(point[axis]) - f64::from(self.max[axis]))
                .max(0.0)
        };
        distance(0).hypot(distance(1))
    }
}

impl Backbone {
    pub fn search(
        &self,
        starts: &[Anchor],
        ends: &[Anchor],
        metric: Metric,
    ) -> Result<Option<BackbonePath>, BackboneError> {
        if starts
            .iter()
            .chain(ends)
            .any(|&(node, _)| node as usize >= self.node_count)
        {
            return Err(INVALID_INDEX);
        }
        let ch = metric == Metric::Fastest;
        let valid = |&(_, cost): &Anchor| cost.is_finite() && cost >= 0.0;
        let mut active = [Frontier::default(), Frontier::default()];
        let bounds = [starts, ends].map(|anchors| {
            Bounds::new(
                anchors
                    .iter()
                    .filter(|entry| valid(entry))
                    .map(|&(node, _)| self.point(node)),
            )
        });
        let potential = |node, side: usize| {
            if ch || self.distance_scale == 0.0 {
                return 0.0;
            }
            let point = self.point(node);
            (bounds[1 - side].distance(point) - bounds[side].distance(point)) * self.distance_scale
                / 2.0
        };
        for (side, anchors) in [starts, ends].into_iter().enumerate() {
            for (anchor, &(node, cost)) in anchors.iter().enumerate().filter(|(_, a)| valid(a)) {
                active[side].update(
                    node,
                    Label {
                        cost,
                        previous: Previous::Anchor(anchor as u32),
                    },
                    potential(node, side),
                );
            }
        }
        if active.iter().any(|side| side.heap.is_empty()) {
            return Ok(None);
        }
        let mut meeting = None;
        let mut best = f64::INFINITY;
        for (&node, label) in &active[0].labels {
            if let Some(other) = active[1].labels.get(&node) {
                let cost = label.cost + other.cost;
                if cost < best {
                    best = cost;
                    meeting = Some(node);
                }
            }
        }
        while {
            let [left, right] = active.each_mut().map(Frontier::lower_bound);
            if ch {
                left.min(right) < best
            } else if left.is_finite() && right.is_finite() {
                left + right < best
            } else {
                left.is_finite() || right.is_finite()
            }
        } {
            let side = usize::from(active[0].lower_bound() > active[1].lower_bound());
            let item = active[side].heap.pop().unwrap();
            let label = active[side].labels[&item.node];
            let forward = side == 0;
            for arc in self.adjacent(item.node, forward)? {
                let (id, arc) = arc?;
                let node = if forward { arc.to } else { arc.from };
                let weight = if ch {
                    if node <= item.node {
                        continue;
                    }
                    arc.seconds
                } else {
                    let ArcDetail::Base { meters, .. } = arc.detail else {
                        continue;
                    };
                    meters
                };
                let cost = label.cost + f64::from(weight);
                let improved = active[side].update(
                    node,
                    Label {
                        cost,
                        previous: Previous::Arc(id),
                    },
                    potential(node, side),
                );
                if improved && let Some(other) = active[1 - side].labels.get(&node) {
                    let total = cost + other.cost;
                    if total < best {
                        best = total;
                        meeting = Some(node);
                    }
                }
            }
        }
        let mut arcs = Vec::new();
        let mut anchor = [0; 2];
        let Some(meeting) = meeting else {
            return Ok(None);
        };
        for (side, frontier) in active.iter().enumerate() {
            let mut cursor = meeting;
            loop {
                match frontier.labels.get(&cursor).ok_or(INVALID_INDEX)?.previous {
                    Previous::Anchor(index) => {
                        anchor[side] = index as usize;
                        break;
                    }
                    Previous::Arc(id) => {
                        if arcs.len() == self.node_count {
                            return Err(INVALID_INDEX);
                        }
                        arcs.push(id);
                        let arc = self.arc(id)?;
                        cursor = if side == 0 { arc.from } else { arc.to };
                    }
                }
            }
            if side == 0 {
                arcs.reverse();
            }
        }
        Ok(Some(BackbonePath {
            start: anchor[0],
            end: anchor[1],
            arcs,
        }))
    }
}
