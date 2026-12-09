use overture_schema::parse_fixtures;
use serde_json::{Value, json};
use transport_ir::{
    Access, Coord, Direction::*, EdgeId, LocalTime, MeasuredLine, Mode, Transport, TravelContext,
    azimuth, distance, interpolate,
};

fn connector(id: &str, point: Coord) -> Value {
    json!({"type":"connector","id":id,"geometry":{"type":"Point","coordinates":point}})
}

fn road(id: &str, points: &[Coord], connectors: &[(&str, Option<f64>)]) -> Value {
    let refs: Vec<_> = connectors
        .iter()
        .map(|(id, at)| json!({"connector_id":id,"at":at}))
        .collect();
    json!({"type":"segment","id":id,"subtype":"road","class":"primary","connectors":refs,
           "geometry":{"type":"LineString","coordinates":points}})
}

fn build(rows: &[Value]) -> Result<Transport, transport_ir::BuildError> {
    Transport::build(
        "synthetic",
        &parse_fixtures(&serde_json::to_string(rows).unwrap()).unwrap(),
    )
}

#[test]
fn geodesic_interpolation_round_trips_both_gers_endpoints() {
    let a = [139.0, 35.0];
    let middle = [139.005, 35.003];
    let b = [139.012, 35.0];
    let first = interpolate(a, middle, 0.67);
    let second = interpolate(middle, b, 0.29);
    let rows = [
        connector("a", a),
        connector("start", first),
        connector("end", second),
        connector("b", b),
        road(
            "road",
            &[a, middle, b],
            &[
                ("a", None),
                ("start", None),
                ("end", None),
                ("b", Some(1.0)),
            ],
        ),
    ];
    let topology = build(&rows).unwrap();
    assert_eq!(topology.edges.len(), 3);
    let edge = &topology.edges[1];
    let directed = EdgeId {
        edge: 1,
        direction: Backward,
    };
    let gers = topology.gers_interval(directed, edge.end, edge.start);
    let original = &topology.originals[0].line;
    assert_eq!(gers.gers_id, "road");
    assert_eq!(gers.direction, Backward);
    assert!(gers.between_start <= gers.between_end);
    assert!(distance(original.point_at(gers.between_start), first) <= 0.10);
    assert!(distance(original.point_at(gers.between_end), second) <= 0.10);
    assert_eq!(
        topology.edge_shape(directed, edge.end, edge.start).first(),
        Some(&second)
    );
    assert!(azimuth([179., 0.], [-179., 0.]) == 90.);
    assert!((distance([179., 0.], [-179., 0.]) - 222638.9816).abs() < 0.001);
}

#[test]
fn missing_at_rejects_self_crossing_ambiguous_projection() {
    let a = [-0.001, -0.001];
    let b = [0.001, -0.001];
    let points = [a, [0.001, 0.001], [-0.001, 0.001], b];
    let rows = [
        connector("a", a),
        connector("b", b),
        connector("cross", [0., 0.]),
        road(
            "bow",
            &points,
            &[("a", Some(0.)), ("b", Some(1.)), ("cross", None)],
        ),
    ];
    assert!(build(&rows).unwrap_err().reason.contains("ambiguous"));
}

#[test]
fn coincident_connectors_and_crossings_do_not_create_shared_nodes() {
    let a = [-0.001, 0.];
    let b = [0.001, 0.];
    let c = [0., -0.001];
    let d = [0., 0.001];
    let rows = [
        connector("a", a),
        connector("b", b),
        connector("c", c),
        connector("d", d),
        connector("upper", [0., 0.]),
        connector("lower", [0., 0.]),
        road(
            "upper",
            &[a, b],
            &[("a", Some(0.)), ("upper", Some(0.5)), ("b", Some(1.))],
        ),
        road(
            "lower",
            &[c, d],
            &[("c", Some(0.)), ("lower", Some(0.5)), ("d", Some(1.))],
        ),
    ];
    let graph = build(&rows).unwrap();
    let lower = graph.edges[0].end_node;
    let upper = graph.edges[2].end_node;
    assert_eq!(graph.nodes[lower].point, graph.nodes[upper].point);
    assert_ne!(lower, upper);
    let mut invalid = rows;
    invalid[6]["connectors"]
        .as_array_mut()
        .unwrap()
        .push(json!({"connector_id":"lower","at":0.5}));
    assert!(
        build(&invalid)
            .unwrap_err()
            .reason
            .contains("distinct connectors")
    );
}

#[test]
fn only_semantically_redundant_boundary_snaps_to_connector() {
    let a = [0., 0.];
    let b = [0.001, 0.];
    let mid = interpolate(a, b, 0.5);
    let mut segment = road(
        "r",
        &[a, b],
        &[("a", Some(0.)), ("c", Some(0.5)), ("b", Some(1.))],
    );
    segment["subclass"] = json!("link");
    segment["subclass_rules"] = json!([{"between":[0.5003,1.],"value":"link"}]);
    let mut rows = [
        connector("a", a),
        connector("b", b),
        connector("c", mid),
        segment,
    ];
    assert_eq!(build(&rows).unwrap().edges.len(), 2);
    rows[3]["subclass_rules"][0]["value"] = json!("ramp");
    let graph = build(&rows).unwrap();
    assert_eq!(graph.edges.len(), 3);
    assert!(
        graph.edge_length(EdgeId {
            edge: 1,
            direction: Forward
        }) < 0.05
    );
    assert_eq!(graph.edges[2].attributes.subclass.as_deref(), Some("ramp"));
}

#[test]
fn ordered_access_preserves_unknown_and_direction_specific_overrides() {
    let a = [0., 0.];
    let b = [0.001, 0.];
    let mut segment = road("r", &[a, b], &[("a", Some(0.)), ("b", Some(1.))]);
    segment["road_flags"] = json!(["is_link"]);
    segment["subclass"] = json!("driveway");
    segment["access_restrictions"] = json!([
        {"access_type":"denied","when":{"mode":["motor_vehicle"]}},
        {"access_type":"allowed","when":{"mode":["car"],"heading":"forward","during":"Mo-Fr 08:00-10:00"}},
        {"access_type":"denied","when":{"mode":["car"],"heading":"forward","using":["delivery"]}}
    ]);
    let graph = build(&[connector("a", a), connector("b", b), segment]).unwrap();
    let edge = &graph.edges[0];
    let mut car = TravelContext::new(Mode::Car);
    assert_eq!(edge.attributes.subclass.as_deref(), Some("driveway"));
    assert_eq!(edge.access(&car, Backward), Access::Denied);
    assert_eq!(edge.access(&car, Forward), Access::Unknown);
    car.local_time = Some(LocalTime {
        weekday: 1,
        minute: 540,
    });
    assert_eq!(edge.access(&car, Forward), Access::Unknown);
    car.purpose = Some("through".into());
    assert_eq!(edge.access(&car, Forward), Access::Allowed);
    car.purpose = Some("delivery".into());
    assert_eq!(edge.access(&car, Forward), Access::Denied);
    assert_eq!(
        edge.access(&TravelContext::new(Mode::Bicycle), Backward),
        Access::Allowed
    );
}

#[test]
fn restriction_resolves_both_origins_and_every_directed_via_edge() {
    let a = [-0.001, 0.];
    let b = [0., 0.];
    let c = [0.001, 0.];
    let d = [0., 0.001];
    let e = [0., 0.002];
    let f = [0.001, 0.002];
    let mut origin = road(
        "a",
        &[a, b, c],
        &[("a", Some(0.)), ("b", Some(0.5)), ("c", Some(1.))],
    );
    origin["prohibited_transitions"] = json!([
        {"sequence":[{"connector_id":"b","segment_id":"b"}],"final_heading":"forward"},
        {"sequence":[{"connector_id":"b","segment_id":"b"},{"connector_id":"d","segment_id":"c"},{"connector_id":"e","segment_id":"d"}],"final_heading":"backward",
         "between":[0.,0.5],"when":{"heading":"forward","mode":["car"]}}
    ]);
    let graph = build(&[
        connector("a", a),
        connector("b", b),
        connector("c", c),
        connector("d", d),
        connector("e", e),
        connector("f", f),
        origin,
        road("b", &[b, d], &[("b", Some(0.)), ("d", Some(1.))]),
        road("c", &[d, e], &[("d", Some(0.)), ("e", Some(1.))]),
        road("d", &[f, e], &[("f", Some(0.)), ("e", Some(1.))]),
    ])
    .unwrap();
    assert_eq!(graph.restrictions.len(), 3);
    assert_eq!(graph.restrictions[0].edges[0].direction, Forward);
    assert_eq!(graph.restrictions[1].edges[0].direction, Backward);
    let restriction = &graph.restrictions[2];
    assert_eq!(restriction.edges.len(), 4);
    assert_eq!(restriction.edges.last().unwrap().direction, Backward);
    for pair in restriction.edges.windows(2) {
        assert_eq!(graph.ends(pair[0]).1, graph.ends(pair[1]).0);
    }
    assert_eq!(restriction.when.mode, [Mode::Car]);
    assert!(restriction.when.heading.is_none());
}

#[test]
fn projection_at_a_shared_vertex_is_single_minimum() {
    let line = MeasuredLine::new(vec![[0., 0.], [0.001, 0.], [0.001, 0.001]]).unwrap();
    let candidates = line.project_range([0.001, 0.], 0., 1.);
    assert_eq!(candidates.len(), 1);
    assert!(candidates[0].distance < 0.001);
}

#[test]
fn original_cumulative_table_keeps_repeated_vertices() {
    let points = [[0.0, 0.0], [0.001, 0.0], [0.001, 0.0], [0.002, 0.0]];
    let line = MeasuredLine::new(points.to_vec()).unwrap();
    assert_eq!(line.vertices(), points);
    assert_eq!(line.cumulative().len(), points.len());
    assert_eq!(line.cumulative()[1], line.cumulative()[2]);
    assert!(line.is_valid());
}

#[test]
fn snapping_distinct_nearby_connectors_cannot_collapse_a_split() {
    let a = [0.0, 0.0];
    let b = [0.00001, 0.0];
    let mid = interpolate(a, b, 0.5);
    let rows = [
        connector("a", a),
        connector("b", b),
        connector("left", mid),
        connector("right", mid),
        road(
            "r",
            &[a, b],
            &[
                ("a", Some(0.0)),
                ("left", Some(0.4)),
                ("right", Some(0.6)),
                ("b", Some(1.0)),
            ],
        ),
    ];
    assert!(build(&rows).unwrap_err().reason.contains("collapses"));
}
