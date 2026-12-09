use match_core::Automaton;
use route_core::backbone::{Arc, ArcDetail, REVERSED, UNKNOWN, connector_key, quantize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use transport_ir::{Direction, Edge, EdgeCost, EdgeId, Mode, Transport, TravelContext};

pub struct Graph {
    pub points: Vec<[i32; 2]>,
    pub arcs: Vec<Arc>,
    pub ports: Vec<(u64, u32)>,
    pub distance_scale: f32,
}

pub struct Chain {
    pub edges: Vec<EdgeId>,
    ends: [usize; 2],
    costs: [Option<EdgeCost>; 2],
}

pub fn fractions(edge: &Edge, direction: Direction) -> (f64, f64) {
    match direction {
        Direction::Forward => (edge.start, edge.end),
        Direction::Backward => (edge.end, edge.start),
    }
}

fn reverse(edge: EdgeId) -> EdgeId {
    EdgeId {
        edge: edge.edge,
        direction: Direction::BOTH[1 - edge.direction as usize],
    }
}

fn reduce(transport: &Transport) -> (Vec<Chain>, Vec<bool>) {
    let context = TravelContext::new(Mode::Car);
    let mut adjacency = vec![Vec::new(); transport.nodes.len()];
    let costs: Vec<_> = transport
        .edges
        .iter()
        .enumerate()
        .map(|(edge, value)| {
            let length =
                (value.end - value.start) * transport.originals[value.original].line.length();
            let costs = Direction::BOTH
                .map(|direction| value.route_cost(&context, direction, length, false));
            if costs.iter().any(Option::is_some) {
                adjacency[value.start_node].push(EdgeId {
                    edge,
                    direction: Direction::Forward,
                });
                adjacency[value.end_node].push(EdgeId {
                    edge,
                    direction: Direction::Backward,
                });
            }
            costs
        })
        .collect();
    let mut anchors: Vec<_> = adjacency.iter().map(|edges| edges.len() != 2).collect();
    let mut closed = vec![false; transport.nodes.len()];
    for restriction in &transport.restrictions {
        for (index, &edge) in restriction.edges.iter().enumerate() {
            let (from, to) = transport.ends(edge);
            anchors[from] = true;
            anchors[to] = true;
            if index + 1 < restriction.edges.len() {
                closed[to] = true;
            }
        }
    }
    // Preserve directional dead ends so a legal approach can still enter or exit
    // the backbone at a connector where the available directions change.
    for (node, edges) in adjacency.iter().enumerate() {
        if let &[left, right] = edges.as_slice() {
            let present = |edge: EdgeId| costs[edge.edge][edge.direction as usize].is_some();
            anchors[node] |= present(reverse(left)) != present(right)
                || present(reverse(right)) != present(left);
        }
    }

    let mut used = vec![false; transport.edges.len()];
    let mut chains = Vec::new();
    let mut pending: VecDeque<_> = (0..anchors.len()).filter(|&node| anchors[node]).collect();
    // Degree-two rings have no initial anchor. Their first unused edge supplies one.
    let rings = (0..anchors.len()).filter(|&node| adjacency[node].len() == 2);
    let mut rings = rings.peekable();
    while let Some(node) = pending.pop_front().or_else(|| rings.next()) {
        for &first in &adjacency[node] {
            if used[first.edge] {
                continue;
            }
            anchors[node] = true;
            let mut chain = Chain {
                edges: Vec::new(),
                ends: [node, node],
                costs: [Some(EdgeCost::default()); 2],
            };
            let mut edge = first;
            let mut length = 0.0;
            loop {
                used[edge.edge] = true;
                chain.edges.push(edge);
                let costs_here = &costs[edge.edge];
                let direction = edge.direction as usize;
                length += costs_here[direction]
                    .or(costs_here[1 - direction])
                    .unwrap()
                    .distance_m;
                for (side, aggregate) in chain.costs.iter_mut().enumerate() {
                    *aggregate =
                        aggregate
                            .zip(costs_here[direction ^ side])
                            .map(|(mut sum, next)| {
                                sum += next;
                                sum
                            });
                }
                let (_, next) = transport.ends(edge);
                if anchors[next] || length >= 2000.0 && transport.nodes[next].connector_id.is_some()
                {
                    if !anchors[next] {
                        anchors[next] = true;
                        pending.push_back(next);
                    }
                    chain.ends[1] = next;
                    break;
                }
                edge = adjacency[next]
                    .iter()
                    .copied()
                    .find(|&candidate| candidate != reverse(edge))
                    .unwrap();
            }
            chains.push(chain);
        }
    }
    (chains, closed)
}

pub fn build(transport: &Transport) -> (Graph, Vec<Chain>) {
    let (chains, closed) = reduce(transport);
    let automaton = Automaton::new(&transport.restrictions);
    let mut transitions = vec![Vec::new(); transport.nodes.len()];
    for (id, chain) in chains.iter().enumerate() {
        for side in 0..2 {
            if chain.costs[side].is_some() {
                transitions[chain.ends[side]].push((id, side));
            }
        }
    }
    let mut states = BTreeSet::new();
    for (id, chain) in chains.iter().enumerate() {
        if chain.costs.iter().any(Option::is_some) {
            for node in chain.ends {
                states.insert((node, 0));
            }
        }
        debug_assert!(id < UNKNOWN as usize);
    }
    for restriction in &transport.restrictions {
        let mut state = 0;
        for &edge in restriction.edges.iter().take(restriction.edges.len() - 1) {
            state = automaton.advance(state, edge);
            if !automaton.matched(state).is_empty() {
                break;
            }
            states.insert((transport.ends(edge).1, state));
        }
    }
    let ids: BTreeMap<_, _> = states
        .into_iter()
        .enumerate()
        .map(|(id, pair)| (pair, id as u32))
        .collect();
    let mut graph = Graph {
        points: Vec::with_capacity(ids.len()),
        arcs: Vec::new(),
        ports: Vec::new(),
        distance_scale: f32::INFINITY,
    };
    for (&(node, state), &from) in &ids {
        let point = quantize(transport.nodes[node].point);
        graph.points.push(point);
        if state == 0 && !closed[node] {
            if let Some(id) = &transport.nodes[node].connector_id {
                graph.ports.push((connector_key(id), from));
            }
        }
        for &(id, side) in &transitions[node] {
            let chain = &chains[id];
            let cost = chain.costs[side].unwrap();
            let symbol = if side == 0 {
                chain.edges[0]
            } else {
                reverse(*chain.edges.last().unwrap())
            };
            // Edges mentioned in a restriction are always singleton chains.
            let next = automaton.advance(state, symbol);
            if !automaton.matched(next).is_empty() {
                continue;
            }
            let to_node = chain.ends[1 - side];
            let to = ids[&(to_node, next)];
            let target = quantize(transport.nodes[to_node].point);
            let distance = f64::from(point[0] - target[0]).hypot(f64::from(point[1] - target[1]));
            let meters = cost.distance_m as f32;
            if distance > 0.0 {
                graph.distance_scale = graph
                    .distance_scale
                    .min((f64::from(meters) / distance) as f32);
            }
            let mut shape = id as u32;
            if side == 1 {
                shape |= REVERSED;
            }
            if cost.access_unknown {
                shape |= UNKNOWN;
            }
            graph.arcs.push(Arc {
                from,
                to,
                seconds: cost.duration_s as f32,
                detail: ArcDetail::Base { meters, shape },
            });
        }
    }
    graph.distance_scale = if graph.distance_scale.is_finite() {
        graph.distance_scale * (1.0 - f32::EPSILON)
    } else {
        0.0
    };
    (graph, chains)
}

pub fn spatial_order(chains: &[Chain], transport: &Transport) -> Vec<usize> {
    fn spread(mut value: u64) -> u64 {
        value = (value | (value << 16)) & 0x0000_ffff_0000_ffff;
        value = (value | (value << 8)) & 0x00ff_00ff_00ff_00ff;
        value = (value | (value << 4)) & 0x0f0f_0f0f_0f0f_0f0f;
        value = (value | (value << 2)) & 0x3333_3333_3333_3333;
        (value | (value << 1)) & 0x5555_5555_5555_5555
    }
    let mut indices: Vec<_> = (0..chains.len()).collect();
    indices.sort_unstable_by_key(|&id| {
        let [start, end] = chains[id].ends.map(|node| transport.nodes[node].point);
        let [x, y] = quantize([(start[0] + end[0]) / 2.0, (start[1] + end[1]) / 2.0]);
        let x = (x as u32 ^ (1 << 31)) as u64;
        let y = (y as u32 ^ (1 << 31)) as u64;
        (spread(x) | (spread(y) << 1), id)
    });
    indices
}
