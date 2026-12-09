use crate::topology::Graph;
use route_core::backbone::{Arc, ArcDetail};
use std::{
    cmp::{Ordering, Reverse},
    collections::BinaryHeap,
};

struct Links {
    outgoing: Vec<Vec<u32>>,
    incoming: Vec<Vec<u32>>,
    rank: Vec<u32>,
    level: Vec<u32>,
}

impl Links {
    fn new(nodes: usize, arcs: &[Arc]) -> Self {
        let mut graph = Self {
            outgoing: vec![Vec::new(); nodes],
            incoming: vec![Vec::new(); nodes],
            rank: vec![u32::MAX; nodes],
            level: vec![0; nodes],
        };
        for (id, arc) in arcs.iter().enumerate() {
            if arc.from != arc.to {
                graph.insert(arc, id as u32);
            }
        }
        graph
    }

    fn insert(&mut self, arc: &Arc, id: u32) {
        self.outgoing[arc.from as usize].push(id);
        self.incoming[arc.to as usize].push(id);
    }

    fn importance(&self, node: usize) -> i64 {
        let incoming = self.incoming[node].len() as i64;
        let outgoing = self.outgoing[node].len() as i64;
        (incoming * outgoing - incoming - outgoing) * 4 + i64::from(self.level[node])
    }

    fn remove(&mut self, node: usize, rank: u32, arcs: &[Arc]) -> (Vec<u32>, Vec<u32>) {
        let incoming = std::mem::take(&mut self.incoming[node]);
        let outgoing = std::mem::take(&mut self.outgoing[node]);
        self.rank[node] = rank;
        let level = self.level[node] + 1;
        for &id in &incoming {
            let from = arcs[id as usize].from as usize;
            self.outgoing[from].retain(|&edge| edge != id);
            self.level[from] = self.level[from].max(level);
        }
        for &id in &outgoing {
            let to = arcs[id as usize].to as usize;
            self.incoming[to].retain(|&edge| edge != id);
            self.level[to] = self.level[to].max(level);
        }
        (incoming, outgoing)
    }
}

pub fn build(graph: &mut Graph) {
    let count = graph.points.len();
    let mut active = Links::new(count, &graph.arcs);
    let mut queue: BinaryHeap<_> = (0..count)
        .map(|node| Reverse((active.importance(node), node)))
        .collect();
    let mut witness = Witness::new(count);
    for rank in 0..count {
        let contracted = loop {
            let Reverse((previous, node)) = queue.pop().unwrap();
            if active.rank[node] != u32::MAX {
                continue;
            }
            let current = active.importance(node);
            if previous != current {
                queue.push(Reverse((current, node)));
                continue;
            }
            break node;
        };
        let (incoming, outgoing) = active.remove(contracted, rank as u32, &graph.arcs);
        let mut shortcuts = Vec::new();
        for &left in &incoming {
            let start = graph.arcs[left as usize];
            let limit = outgoing
                .iter()
                .filter_map(|&right| {
                    let end = graph.arcs[right as usize];
                    (start.from != end.to).then_some(start.seconds + end.seconds)
                })
                .fold(0.0, f32::max);
            if limit <= 0.0 {
                continue;
            }
            witness.search(&active, &graph.arcs, start, limit, &outgoing);
            for &right in &outgoing {
                let end = graph.arcs[right as usize];
                let seconds = start.seconds + end.seconds;
                if start.from != end.to && witness.cost(end.to) > seconds {
                    shortcuts.push(Arc {
                        from: start.from,
                        to: end.to,
                        seconds,
                        detail: ArcDetail::Shortcut { left, right },
                    });
                }
            }
        }
        shortcuts.sort_unstable_by(|a, b| {
            (a.from, a.to)
                .cmp(&(b.from, b.to))
                .then(a.seconds.total_cmp(&b.seconds))
        });
        shortcuts.dedup_by_key(|arc| (arc.from, arc.to));
        for arc in shortcuts {
            active.insert(&arc, graph.arcs.len() as u32);
            graph.arcs.push(arc);
        }
        for &id in &incoming {
            let node = graph.arcs[id as usize].from as usize;
            queue.push(Reverse((active.importance(node), node)));
        }
        for &id in &outgoing {
            let node = graph.arcs[id as usize].to as usize;
            queue.push(Reverse((active.importance(node), node)));
        }
    }
    let mut points = vec![[0; 2]; count];
    for (node, &rank) in active.rank.iter().enumerate() {
        points[rank as usize] = graph.points[node];
    }
    graph.points = points;
    for arc in &mut graph.arcs {
        arc.from = active.rank[arc.from as usize];
        arc.to = active.rank[arc.to as usize];
    }
    for (_, node) in &mut graph.ports {
        *node = active.rank[*node as usize];
    }
    graph.ports.sort_unstable();
}

#[derive(Debug, Clone, Copy)]
struct QueueEntry {
    cost: f32,
    node: u32,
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
            .cost
            .total_cmp(&self.cost)
            .then(other.node.cmp(&self.node))
    }
}

struct Witness {
    heap: BinaryHeap<QueueEntry>,
    distance: Vec<f32>,
    stamp: Vec<u32>,
    round: u32,
}

impl Witness {
    fn new(count: usize) -> Self {
        Self {
            heap: BinaryHeap::new(),
            distance: vec![0.0; count],
            stamp: vec![0; count],
            round: 0,
        }
    }

    fn cost(&self, node: u32) -> f32 {
        if self.stamp[node as usize] == self.round {
            self.distance[node as usize]
        } else {
            f32::INFINITY
        }
    }

    fn set(&mut self, node: u32, cost: f32) {
        self.stamp[node as usize] = self.round;
        self.distance[node as usize] = cost;
        self.heap.push(QueueEntry { cost, node });
    }

    fn search(&mut self, active: &Links, arcs: &[Arc], start: Arc, limit: f32, targets: &[u32]) {
        self.round += 1;
        self.heap.clear();
        self.set(start.from, 0.0);
        // Stopping early can add a redundant shortcut. It cannot remove a
        // necessary one because every finite label represents an actual walk.
        let mut remaining = 512;
        while let Some(item) = self.heap.pop() {
            if item.cost != self.cost(item.node) {
                continue;
            }
            for &id in &active.outgoing[item.node as usize] {
                let arc = arcs[id as usize];
                let cost = item.cost + arc.seconds;
                if cost <= limit && cost < self.cost(arc.to) {
                    self.set(arc.to, cost);
                }
            }
            remaining -= 1;
            if remaining == 0
                || targets.iter().all(|&target| {
                    let exit = arcs[target as usize];
                    self.cost(exit.to) <= start.seconds + exit.seconds
                })
            {
                break;
            }
        }
    }
}
