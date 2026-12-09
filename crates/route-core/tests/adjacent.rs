use match_core::MatchGraph;
use route_core::{Metric, RouteMode, RouteRequest, RouteStrategy, route_tiles};
use transport_ir::{
    Attributes, Coord, Direction, Edge, EdgeId, MeasuredLine, Node, Original, Restriction,
    Transport,
};

fn roundtrip(
    nodes: &[(&str, Coord)],
    roads: &[(&str, usize, usize)],
    restrictions: Vec<Restriction>,
    bounds: [f64; 4],
) -> MatchGraph {
    let originals = roads
        .iter()
        .map(|&(id, start, end)| Original {
            gers_id: id.into(),
            line: MeasuredLine::new(vec![nodes[start].1, nodes[end].1]).unwrap(),
        })
        .collect();
    let attributes = Attributes {
        class: "residential".into(),
        subclass: None,
        flags: Default::default(),
        speeds: Vec::new(),
        level: None,
        names: None,
        access_rules: Vec::new(),
        destinations: Vec::new(),
        surface: None,
    };
    let edges = roads
        .iter()
        .enumerate()
        .map(|(original, &(_, start_node, end_node))| Edge {
            original,
            start_node,
            end_node,
            start: 0.0,
            end: 1.0,
            attributes: attributes.clone().into(),
        })
        .collect();
    let graph = MatchGraph::new(
        Transport {
            release_id: "synthetic".into(),
            nodes: nodes
                .iter()
                .map(|&(id, point)| Node {
                    point,
                    connector_id: Some(id.into()),
                })
                .collect(),
            originals,
            edges,
            restrictions,
        },
        Some(bounds),
    );
    MatchGraph::decode(&graph.encode().unwrap()).unwrap()
}

#[test]
fn applies_a_turn_rule_from_the_second_tile_to_an_approach_in_the_first() {
    let points = [
        ("start", [139.0, 35.0]),
        ("crossing", [139.001, 35.0]),
        ("end", [139.002, 35.0]),
        ("detour", [139.001, 35.001]),
    ];
    let approach = ("approach", 0, 1);
    let first = roundtrip(
        &points[..2],
        &[approach],
        vec![],
        [138.999, 34.999, 139.0012, 35.002],
    );
    let second = roundtrip(
        &points,
        &[
            ("direct", 1, 2),
            ("detour-start", 1, 3),
            ("detour-end", 3, 2),
            approach,
        ],
        vec![Restriction {
            edges: vec![
                EdgeId {
                    edge: 3,
                    direction: Direction::Forward,
                },
                EdgeId {
                    edge: 0,
                    direction: Direction::Forward,
                },
            ],
            when: Default::default(),
        }],
        [139.0008, 34.999, 139.003, 35.002],
    );
    let request = RouteRequest {
        origin: [139.0001, 35.0],
        destination: [139.0018, 35.0],
        mode: RouteMode::Car,
        metric: Metric::Shortest,
        departure_time: None,
        timezone: None,
    };
    let route = route_tiles(&first, Some(&second), &request).unwrap();
    assert_eq!(route.strategy, RouteStrategy::AdjacentTiles);
    let intervals: Vec<_> = route
        .intervals
        .iter()
        .map(|part| (part.gers_id.as_str(), part.direction))
        .collect();
    use Direction::{Backward, Forward};
    assert_eq!(
        intervals,
        [
            ("approach", Forward),
            ("detour-start", Forward),
            ("detour-end", Forward),
            ("direct", Backward),
        ]
    );
}

#[test]
fn backbone_connections_skip_the_middle_of_a_turn_rule_in_both_directions() {
    use route_core::{Endpoint, RouteError, local_connections};
    let graph = roundtrip(
        &[
            ("start", [139.0, 35.0]),
            ("crossing", [139.001, 35.0]),
            ("end", [139.002, 35.0]),
        ],
        &[("approach", 0, 1), ("exit", 1, 2)],
        vec![Restriction {
            edges: vec![
                EdgeId {
                    edge: 0,
                    direction: Direction::Forward,
                },
                EdgeId {
                    edge: 1,
                    direction: Direction::Forward,
                },
            ],
            when: Default::default(),
        }],
        [138.999, 34.999, 139.003, 35.001],
    );
    let request = RouteRequest {
        origin: [139.0005, 35.0],
        destination: [139.0015, 35.0],
        mode: RouteMode::Car,
        metric: Metric::Fastest,
        departure_time: None,
        timezone: None,
    };
    for endpoint in [Endpoint::Origin, Endpoint::Destination] {
        let connection = local_connections(
            &graph,
            |id| (id == "crossing").then_some(0),
            &request,
            endpoint,
        );
        assert!(matches!(connection, Err(RouteError::Unreachable)));
    }
}

#[test]
fn off_road_endpoints_skip_dead_end_service_ramps_and_distant_motorways() {
    use overture_schema::{AccessRule, AccessType};
    use route_core::{Endpoint, local_connections};

    let one_way_forward = vec![AccessRule {
        access_type: AccessType::Denied,
        between: None,
        when: transport_ir::Condition {
            heading: Some(Direction::Backward),
            ..Default::default()
        },
    }];
    let nodes = [
        ("street-west", [139.0000, 35.0000]),
        ("street-mid", [139.0010, 35.0000]),
        ("street-east", [139.0020, 35.0000]),
        ("origin-dead-end", [139.0002, 35.0006]),
        ("dest-dead-start", [139.0018, 35.0006]),
        ("viaduct-west", [139.0000, 35.00065]),
        ("viaduct-east", [139.0020, 35.00065]),
    ];
    let specs: &[(&str, &str, usize, usize, Vec<AccessRule>)] = &[
        ("street-1", "tertiary", 0, 1, Vec::new()),
        ("street-2", "tertiary", 1, 2, Vec::new()),
        // One-way entry into a dead-end garage near origin (like Sapporo Station).
        ("origin-ramp", "service", 0, 3, one_way_forward.clone()),
        // One-way exit out of a dead-end garage near destination (like Kyoto Station / Odori Park).
        ("dest-ramp", "service", 4, 2, one_way_forward),
        // Elevated motorway slightly closer than the surface street (>20m from the station point).
        ("overhead-motorway", "motorway", 5, 6, Vec::new()),
    ];
    let originals = specs
        .iter()
        .map(|&(id, _, start, end, _)| Original {
            gers_id: id.into(),
            line: MeasuredLine::new(vec![nodes[start].1, nodes[end].1]).unwrap(),
        })
        .collect();
    let edges = specs
        .iter()
        .enumerate()
        .map(|(original, &(_, class, start_node, end_node, ref rules))| Edge {
            original,
            start_node,
            end_node,
            start: 0.0,
            end: 1.0,
            attributes: Attributes {
                class: class.into(),
                subclass: None,
                flags: Default::default(),
                speeds: Vec::new(),
                level: None,
                names: None,
                access_rules: rules.clone(),
                destinations: Vec::new(),
                surface: None,
            }
            .into(),
        })
        .collect();
    let graph = MatchGraph::decode(
        &MatchGraph::new(
            Transport {
                release_id: "synthetic".into(),
                nodes: nodes
                    .iter()
                    .map(|&(id, point)| Node {
                        point,
                        connector_id: Some(id.into()),
                    })
                    .collect(),
                originals,
                edges,
                restrictions: Vec::new(),
            },
            Some([138.999, 34.999, 139.003, 35.002]),
        )
        .encode()
        .unwrap(),
    )
    .unwrap();

    // Points sit ~90m north of the tertiary street, ~20m from dead-end service ramps,
    // and ~38m from the overhead motorway.
    let request = RouteRequest {
        origin: [139.0002, 35.00095],
        destination: [139.0018, 35.00095],
        mode: RouteMode::Car,
        metric: Metric::Fastest,
        departure_time: None,
        timezone: None,
    };

    let route = route_tiles(&graph, None, &request).unwrap();
    let ids: Vec<_> = route.intervals.iter().map(|i| i.gers_id.as_str()).collect();
    assert_eq!(ids, ["street-1", "street-2"]);

    for endpoint in [Endpoint::Origin, Endpoint::Destination] {
        let connections = local_connections(
            &graph,
            |id| (id == "street-mid").then_some(7),
            &request,
            endpoint,
        )
        .unwrap();
        assert_eq!(connections[0].node, 7);
        assert!(
            connections[0]
                .piece
                .intervals
                .iter()
                .all(|part| part.gers_id.starts_with("street-"))
        );
    }
}
