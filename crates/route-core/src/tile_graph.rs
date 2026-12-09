use crate::RouteError;
use match_core::{Automaton, MatchGraph};
use std::collections::{HashMap, HashSet};
use transport_ir::{
    Coord, Direction, Edge, EdgeId, Restriction, Transport, TravelContext, great_circle_distance,
    matches_condition,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct NodeKey {
    pub tile: usize,
    pub node: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TileEdge {
    pub tile: usize,
    pub id: EdgeId,
}

impl TileEdge {
    pub fn reversed(self) -> Self {
        let direction = match self.id.direction {
            Direction::Forward => Direction::Backward,
            Direction::Backward => Direction::Forward,
        };
        Self {
            id: EdgeId {
                direction,
                ..self.id
            },
            ..self
        }
    }
}

enum Turns<'a> {
    Tile(&'a MatchGraph),
    Remapped {
        automaton: Automaton,
        restrictions: Vec<Restriction>,
        reversed: bool,
    },
}

impl Turns<'_> {
    fn tables(&self) -> (&Automaton, &[Restriction], bool) {
        match self {
            Self::Tile(graph) => (graph.automaton(), &graph.transport().restrictions, false),
            Self::Remapped {
                automaton,
                restrictions,
                reversed,
            } => (automaton, restrictions, *reversed),
        }
    }
}

#[derive(Default)]
pub(crate) struct PortalRestrictions {
    required: HashSet<usize>,
    unknown: HashSet<usize>,
}

pub(crate) struct TileGraph<'a> {
    pub tiles: Vec<&'a MatchGraph>,
    peers: [Vec<Option<usize>>; 2],
    second_symbols: Vec<usize>,
    turns: Turns<'a>,
}

impl<'a> TileGraph<'a> {
    pub fn new(
        first: &'a MatchGraph,
        second: Option<&'a MatchGraph>,
        reverse: bool,
    ) -> Result<Self, RouteError> {
        let mut graph = Self {
            tiles: vec![first],
            peers: [Vec::new(), Vec::new()],
            second_symbols: Vec::new(),
            turns: Turns::Tile(first),
        };
        if let Some(second) = second {
            if first.release_id() != second.release_id() {
                return Err(RouteError::IncompatibleRelease);
            }
            if let Some(([aw, as_, ae, an], [bw, bs, be, bn])) = first.bounds().zip(second.bounds())
                && (aw > be || ae < bw || as_ > bn || an < bs)
            {
                return Err(RouteError::NonAdjacentTiles);
            }
            graph.tiles.push(second);
            graph.index_overlap();
        }
        if second.is_some() || reverse {
            let mut restrictions = Vec::new();
            for (tile, source) in graph.tiles.iter().enumerate() {
                for restriction in &source.transport().restrictions {
                    let mut edges: Vec<_> = restriction
                        .edges
                        .iter()
                        .map(|&id| graph.symbol(TileEdge { tile, id }))
                        .collect();
                    if reverse {
                        edges.reverse();
                    }
                    restrictions.push(Restriction {
                        edges,
                        when: restriction.when.clone(),
                    });
                }
            }
            graph.turns = Turns::Remapped {
                automaton: Automaton::new(&restrictions),
                restrictions,
                reversed: reverse,
            };
        }
        Ok(graph)
    }

    fn index_overlap(&mut self) {
        let first = self.tiles[0].transport();
        let second = self.tiles[1].transport();
        let connectors: HashMap<_, _> = first
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(node, part)| Some((part.connector_id.as_deref()?, node)))
            .collect();
        self.peers = [
            vec![None; first.nodes.len()],
            vec![None; second.nodes.len()],
        ];
        for (node, part) in second.nodes.iter().enumerate() {
            if let Some(peer) = part
                .connector_id
                .as_deref()
                .and_then(|id| connectors.get(id))
            {
                self.peers[0][*peer] = Some(node);
                self.peers[1][node] = Some(*peer);
            }
        }
        drop(connectors);

        // The same source segment and linear interval share a DFA symbol in the halo.
        let symbols: HashMap<_, _> = first
            .edges
            .iter()
            .enumerate()
            .map(|(index, edge)| (edge_key(first, edge), index))
            .collect();
        self.second_symbols = second
            .edges
            .iter()
            .enumerate()
            .map(|(index, edge)| {
                symbols
                    .get(&edge_key(second, edge))
                    .copied()
                    .unwrap_or(first.edges.len() + index)
            })
            .collect();
    }

    pub fn transport(&self, tile: usize) -> &Transport {
        self.tiles[tile].transport()
    }

    pub fn edge(&self, edge: TileEdge) -> &Edge {
        &self.transport(edge.tile).edges[edge.id.edge]
    }

    pub fn symbol(&self, edge: TileEdge) -> EdgeId {
        EdgeId {
            edge: if edge.tile == 0 {
                edge.id.edge
            } else {
                self.second_symbols[edge.id.edge]
            },
            direction: edge.id.direction,
        }
    }

    pub fn advance(
        &self,
        state: usize,
        edge: TileEdge,
        context: &TravelContext,
    ) -> Option<(usize, bool)> {
        let (automaton, restrictions, reversed) = self.turns.tables();
        let state = automaton.advance(state, self.symbol(edge));
        let mut unknown = false;
        for &index in automaton.matched(state) {
            let restriction = &restrictions[index];
            let first = if reversed {
                restriction.edges.last()
            } else {
                restriction.edges.first()
            };
            if let Some(first) = first {
                match matches_condition(&restriction.when, context, first.direction) {
                    Some(true) => return None,
                    Some(false) => {}
                    None => unknown = true,
                }
            }
        }
        Some((state, unknown))
    }

    pub fn portal_restrictions(&self, context: &TravelContext) -> PortalRestrictions {
        let (automaton, restrictions, reversed) = self.turns.tables();
        let mut pending = PortalRestrictions::default();
        for rule in restrictions {
            let (Some(first), Some(last)) = (rule.edges.first(), rule.edges.last()) else {
                continue;
            };
            let direction = if reversed {
                last.direction
            } else {
                first.direction
            };
            let known = match matches_condition(&rule.when, context, direction) {
                Some(true) => &mut pending.required,
                None => &mut pending.unknown,
                Some(false) => continue,
            };
            let mut state = 0;
            for &edge in &rule.edges[..rule.edges.len() - 1] {
                state = automaton.advance(state, edge);
                known.insert(state);
            }
        }
        pending
    }

    pub fn can_join_backbone(&self, turn: usize, pending: &PortalRestrictions) -> Option<bool> {
        let (automaton, _, _) = self.turns.tables();
        if automaton.has_pending(turn, |state| pending.required.contains(&state)) {
            return None;
        }
        Some(automaton.has_pending(turn, |state| pending.unknown.contains(&state)))
    }

    pub fn node(&self, tile: usize, node: usize) -> NodeKey {
        if tile == 1
            && let Some(peer) = self.peers[1][node]
        {
            return NodeKey {
                tile: 0,
                node: peer,
            };
        }
        NodeKey { tile, node }
    }

    pub fn point(&self, node: NodeKey) -> Coord {
        self.transport(node.tile).nodes[node.node].point
    }

    pub fn connector(&self, node: NodeKey) -> Option<&str> {
        self.transport(node.tile).nodes[node.node]
            .connector_id
            .as_deref()
    }

    pub fn contains(&self, node: NodeKey) -> bool {
        self.tiles
            .iter()
            .any(|tile| tile.contains(self.point(node)))
    }

    pub fn outgoing(&self, node: NodeKey) -> impl Iterator<Item = TileEdge> + '_ {
        let peer = self.peers[node.tile].get(node.node).copied().flatten();
        self.tiles[node.tile]
            .outgoing(node.node)
            .iter()
            .copied()
            .map(move |id| TileEdge {
                tile: node.tile,
                id,
            })
            .chain(peer.into_iter().flat_map(move |index| {
                let tile = 1 - node.tile;
                self.tiles[tile]
                    .outgoing(index)
                    .iter()
                    .copied()
                    .map(move |id| TileEdge { tile, id })
            }))
    }

    pub fn ends(&self, edge: TileEdge) -> (NodeKey, NodeKey) {
        let (start, end) = self.transport(edge.tile).ends(edge.id);
        (self.node(edge.tile, start), self.node(edge.tile, end))
    }

    pub fn fractions(&self, edge: TileEdge) -> (f64, f64) {
        let part = self.edge(edge);
        match edge.id.direction {
            Direction::Forward => (part.start, part.end),
            Direction::Backward => (part.end, part.start),
        }
    }

    pub fn chord_scale(&self) -> f64 {
        let mut scale: f64 = 0.99;
        // The measured line may end slightly away from its source connector.
        // Bound every arc's chord so the heuristic remains admissible.
        for (tile, graph) in self.tiles.iter().enumerate() {
            let transport = graph.transport();
            for edge in &transport.edges {
                let start = self.point(self.node(tile, edge.start_node));
                let end = self.point(self.node(tile, edge.end_node));
                let chord = great_circle_distance(start, end);
                if chord > 0.0 {
                    let length = transport.originals[edge.original].line.length();
                    scale = scale.min(length * (edge.end - edge.start) / chord);
                }
            }
        }
        scale
    }
}

fn edge_key<'a>(transport: &'a Transport, edge: &Edge) -> (&'a str, u64, u64) {
    (
        &transport.originals[edge.original].gers_id,
        edge.start.to_bits(),
        edge.end.to_bits(),
    )
}
