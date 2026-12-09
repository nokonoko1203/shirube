use match_builder::{
    MatchGraph, MatchOptions, MatchResult, Preset, bench_geojson, build, evaluate, observations,
    run_geojson,
};
use match_core::{BreakReason, MatchGeometry, MatchStatus, ObservationKind};
use overture_schema::{Coord, parse_fixtures};
use serde_json::{Value, json};
use transport_ir::{Direction, Transport, distance, interpolate};

fn connector(id: &str, point: Coord) -> Value {
    json!({"type":"connector","id":id,"geometry":{"type":"Point","coordinates":point}})
}

fn road(id: &str, points: &[Coord], refs: &[(&str, Option<f64>)]) -> Value {
    let refs: Vec<_> = refs
        .iter()
        .map(|(id, at)| json!({"connector_id":id,"at":at}))
        .collect();
    json!({
        "type":"segment","id":id,"subtype":"road","class":"primary","connectors":refs,
        "geometry":{"type":"LineString","coordinates":points}
    })
}

fn one_way(segment: &mut Value) {
    segment["access_restrictions"] =
        json!([{"access_type":"denied","when":{"heading":"backward"}}]);
}

fn graph(rows: &[Value], bounds: Option<[f64; 4]>) -> MatchGraph {
    build(
        Transport::build(
            "synthetic",
            &parse_fixtures(&json!(rows).to_string()).unwrap(),
        )
        .unwrap(),
        bounds,
    )
}

fn gps(points: &[Coord], props: Value) -> String {
    let mut props = props;
    props["input_kind"] = json!("gps");
    json!({
        "type":"Feature","geometry":{"type":"LineString","coordinates":points},
        "properties":props
    })
    .to_string()
}

fn preset() -> Preset {
    Preset {
        candidate_radius_m: 5.0,
        max_distance_m: 1000.0,
        ..Preset::default()
    }
}

fn chain(detour: bool) -> (MatchGraph, String) {
    let [a, b, c, d, e] = [[0., 0.], [0.001, 0.], [0.002, 0.], [0.003, 0.], [0.004, 0.]];
    let join = [0.0035, 0.];
    let mut segments = [
        road("a", &[a, b], &[("n0", Some(0.)), ("n1", Some(1.))]),
        road("b", &[b, c], &[("n1", Some(0.)), ("n2", Some(1.))]),
        road("c", &[c, d], &[("n2", Some(0.)), ("n3", Some(1.))]),
        road(
            "d",
            &[d, e],
            &[("n3", Some(0.)), ("join", Some(0.5)), ("n4", Some(1.))],
        ),
    ];
    for s in &mut segments {
        one_way(s);
    }
    segments[0]["prohibited_transitions"] = json!([{
        "sequence": [
            {"connector_id":"n1","segment_id":"b"},
            {"connector_id":"n2","segment_id":"c"},
            {"connector_id":"n3","segment_id":"d"}
        ], "final_heading":"forward"
    }]);
    let mut rows = vec![
        connector("n0", a),
        connector("n1", b),
        connector("n2", c),
        connector("n3", d),
        connector("n4", e),
        connector("join", join),
    ];
    rows.extend(segments);
    if detour {
        let mut route = road(
            "detour",
            &[d, [0.00325, 0.0003], join],
            &[("n3", Some(0.)), ("join", Some(1.))],
        );
        one_way(&mut route);
        rows.push(route);
    }
    (
        graph(&rows, None),
        gps(
            &[[0.0005, 0.], [0.0015, 0.], [0.0025, 0.], [0.0038, 0.]],
            json!({}),
        ),
    )
}

#[test]
fn multi_via_restriction_carries_across_observations() {
    let (graph, trace) = chain(false);
    let result = run_geojson(&graph, &trace, &preset(), &MatchOptions::default()).unwrap();
    assert_eq!(result.breaks.len(), 1);
    assert_eq!(result.breaks[0].observation, 3);
    assert_eq!(result.breaks[0].reason, BreakReason::Unreachable);
    assert!(matches!(result.geometry, MatchGeometry::MultiLineString(_)));
    assert!(
        !result
            .intervals
            .iter()
            .any(|interval| interval.gers_id == "d")
    );
    assert!(result.trace.is_none());
    let diagnostic = run_geojson(
        &graph,
        &trace,
        &preset(),
        &MatchOptions {
            diagnostic_allow_violations: true,
            ..MatchOptions::default()
        },
    )
    .unwrap();
    assert!(diagnostic.breaks.is_empty());
    assert_eq!(diagnostic.diagnostic_violations, 1);
}

#[test]
fn multi_via_restriction_keeps_a_legal_detour() {
    let (graph, trace) = chain(true);
    let result = run_geojson(
        &graph,
        &trace,
        &preset(),
        &MatchOptions {
            trace: true,
            ..MatchOptions::default()
        },
    )
    .unwrap();
    assert!(result.breaks.is_empty());
    assert_eq!(result.diagnostic_violations, 0);
    let ids: Vec<_> = result
        .intervals
        .iter()
        .map(|interval| interval.gers_id.as_str())
        .collect();
    assert_eq!(ids, ["a", "b", "c", "detour", "d"]);
    assert!(
        result
            .trace
            .unwrap()
            .selected
            .last()
            .unwrap()
            .terms
            .contains_key("segment_shape_diff")
    );
}

#[test]
fn entering_mid_pattern_retains_access_to_destination() {
    let (graph, _) = chain(false);
    let input = gps(&[[0.0015, 0.], [0.0025, 0.], [0.0038, 0.]], json!({}));
    let result = run_geojson(&graph, &input, &preset(), &MatchOptions::default()).unwrap();
    assert!(result.breaks.is_empty());
    assert_eq!(result.intervals.last().unwrap().gers_id, "d");
}

#[test]
fn uses_original_geometry_for_both_reverse_interval_endpoints() {
    let [a, bend, b] = [[139.0, 35.], [139.001, 35.001], [139.003, 35.]];
    let edge = road("bent", &[a, bend, b], &[("a", Some(0.)), ("b", Some(1.))]);
    let graph = graph(&[connector("a", a), connector("b", b), edge], None);
    let first = interpolate(a, bend, 0.28);
    let last = interpolate(bend, b, 0.72);
    let input = json!({"type":"LineString","coordinates":[last,bend,first]}).to_string();
    let result = run_geojson(&graph, &input, &preset(), &MatchOptions::default()).unwrap();
    let original = &graph.transport().originals[0].line;
    assert!(result.breaks.is_empty());
    assert_eq!(result.intervals.len(), 1);
    let interval = &result.intervals[0];
    assert_eq!(interval.direction, Direction::Backward);
    assert!(interval.between_start < interval.between_end);
    assert!(distance(original.point_at(interval.between_start), first) <= 0.10);
    assert!(distance(original.point_at(interval.between_end), last) <= 0.10);
    let interval_json = serde_json::to_value(interval).unwrap();
    assert_eq!(
        interval_json["geometry"],
        serde_json::to_value(result.geometry).unwrap()
    );
    let geometry = interval_json["geometry"]["coordinates"].as_array().unwrap();
    assert!(geometry.len() >= 3);
    assert!(geometry.windows(2).all(|pair| pair[0] != pair[1]));
    let start: Coord = serde_json::from_value(geometry[0].clone()).unwrap();
    let end: Coord = serde_json::from_value(geometry.last().unwrap().clone()).unwrap();
    assert!(distance(start, last) <= 0.10);
    assert!(distance(end, first) <= 0.10);
}

fn parallel() -> MatchGraph {
    let [a, b] = [[0., 0.], [0.004, 0.]];
    let mut overhead = road(
        "overhead",
        &[a, b],
        &[("a-up", Some(0.)), ("b-up", Some(1.))],
    );
    overhead["class"] = json!("motorway");
    graph(
        &[
            connector("a", a),
            connector("b", b),
            connector("a-up", a),
            connector("b-up", b),
            overhead,
            road("ground", &[a, b], &[("a", Some(0.)), ("b", Some(1.))]),
        ],
        None,
    )
}

#[test]
fn abstains_between_overlapping_nonconnecting_roads() {
    let graph = parallel();
    let input = gps(&[[0.001, 0.], [0.003, 0.]], json!({}));
    let result = run_geojson(&graph, &input, &preset(), &MatchOptions::default()).unwrap();
    assert!(result.breaks.is_empty());
    assert_eq!(result.intervals.len(), 1);
    assert_eq!(result.intervals[0].status, MatchStatus::Ambiguous);
    assert_eq!(result.competitions.len(), 1);
    assert_eq!(result.competitions[0].best_interval_range, Some([0, 1]));
    assert!(result.competitions[0].alternative[0].geometry.is_some());
    assert_ne!(
        result.competitions[0].alternative[0].gers_id,
        result.intervals[0].gers_id
    );
}

#[test]
fn local_time_is_applied_at_turn_and_missing_zone_is_unknown() {
    let [a, b, c] = [[0., 0.], [0.001, 0.], [0.002, 0.]];
    let mut approach = road("approach", &[a, b], &[("a", Some(0.)), ("b", Some(1.))]);
    let mut exit = road("exit", &[b, c], &[("b", Some(0.)), ("c", Some(1.))]);
    one_way(&mut approach);
    one_way(&mut exit);
    approach["prohibited_transitions"] = json!([{
        "sequence":[{"connector_id":"b","segment_id":"exit"}],
        "final_heading":"forward","when":{"mode":["motor_vehicle"],"during":"Mo-Fr 09:00-10:00"}
    }]);
    let graph = graph(
        &[
            connector("a", a),
            connector("b", b),
            connector("c", c),
            approach,
            exit,
        ],
        None,
    );
    let search = gps(
        &[[0.0005, 0.], [0.0015, 0.]],
        json!({
            "timestamps":["2026-02-02T00:00:10Z","2026-02-02T00:00:28Z"]
        }),
    );
    let timed = run_geojson(
        &graph,
        &search,
        &preset(),
        &MatchOptions {
            timezone: Some("Asia/Tokyo".to_owned()),
            ..MatchOptions::default()
        },
    )
    .unwrap();
    assert_eq!(timed.breaks[0].reason, BreakReason::Unreachable);
    let utc = run_geojson(
        &graph,
        &search,
        &preset(),
        &MatchOptions {
            timezone: Some("UTC".to_owned()),
            ..MatchOptions::default()
        },
    )
    .unwrap();
    assert!(utc.breaks.is_empty());
    assert!(!utc.access_unknown);
    let unknown = run_geojson(&graph, &search, &preset(), &MatchOptions::default()).unwrap();
    assert!(unknown.breaks.is_empty());
    assert!(unknown.access_unknown);
}

#[test]
fn preserves_gaps_and_aggregates_stops_without_resampling_gps() {
    let [a, b] = [[0., 0.], [0.004, 0.]];
    let graph = graph(
        &[
            connector("a", a),
            connector("b", b),
            road("road", &[a, b], &[("a", Some(0.)), ("b", Some(1.))]),
        ],
        None,
    );
    let input = gps(
        &[[0.001, 0.], [0.00101, 0.], [0.00099, 0.], [0.003, 0.]],
        json!({
            "timestamps":[0,5,11,90],"headings":[90,90,90,90]
        }),
    );
    let observed = observations(&input, &preset()).unwrap();
    assert_eq!(observed.points.len(), 2);
    assert_eq!(
        observed.points[0].kind,
        ObservationKind::Stop { dwell_s: 11.0 }
    );
    assert_eq!(observed.points[0].heading_deg, None);
    assert_eq!(observed.legs[0].gap.as_ref().unwrap().elapsed_s, Some(79.0));
    let result = run_geojson(&graph, &input, &preset(), &MatchOptions::default()).unwrap();
    assert_eq!(result.intervals[0].status, MatchStatus::EstimatedGap);
}

#[test]
fn distinguishes_missing_candidates_extract_boundary_and_search_cutoff() {
    let [a, b] = [[0., 0.], [0.004, 0.]];
    let graph = graph(
        &[
            connector("a", a),
            connector("b", b),
            road("road", &[a, b], &[("a", Some(0.)), ("b", Some(1.))]),
        ],
        Some([-0.01, -0.01, 0.01, 0.01]),
    );
    let reason = |target, preset: &Preset| {
        let input = gps(&[[0.001, 0.], target], json!({}));
        run_geojson(&graph, &input, preset, &MatchOptions::default())
            .unwrap()
            .breaks[0]
            .reason
    };
    assert_eq!(reason([0.003, 0.001], &preset()), BreakReason::NoCandidate);
    assert_eq!(
        reason([0.013, 0.], &preset()),
        BreakReason::OutOfExtractBounds
    );
    assert_eq!(
        reason(
            [0.003, 0.],
            &Preset {
                max_distance_m: 25.0,
                ..preset()
            }
        ),
        BreakReason::SearchBudgetExceeded
    );
}

#[test]
fn validates_preset_keys_and_input_contract() {
    assert!(Preset::from_toml("[transition]\nroad_speed_fit = 1").is_err());
    assert!(Preset::from_toml("max_candidates = 0").is_err());
    assert!(Preset::from_toml("max_distance_m = nan").is_err());
    assert!(Preset::from_toml("[transition]\nroad_class_speed_fit = 1").is_ok());
    let invalid = gps(&[[0., 0.], [0.001, 0.]], json!({"speeds":[1.]}));
    assert!(observations(&invalid, &preset()).is_err());
    let inverted = gps(&[[0., 0.], [0.001, 0.]], json!({"timestamps":[2,1]}));
    assert!(observations(&inverted, &preset()).is_err());
    let duplicates = gps(&[[0., 0.], [0., 0.]], json!({}));
    assert!(observations(&duplicates, &preset()).is_err());
}

#[test]
fn archive_round_trips_restrictions_and_rejects_corrupt_offsets() {
    let (graph, trace) = chain(false);
    let mut binary = graph.encode().unwrap();
    assert_eq!(&binary[..6], b"SHROMG");
    let transport = MatchGraph::decode_transport(&binary).unwrap();
    assert_eq!(transport.release_id, "synthetic");
    assert_eq!(
        transport.restrictions.len(),
        graph.transport().restrictions.len()
    );
    let restored = MatchGraph::decode(&binary).unwrap();
    assert_eq!(restored.release_id(), "synthetic");
    assert_eq!(restored.encode().unwrap(), binary);
    let result = run_geojson(&restored, &trace, &preset(), &MatchOptions::default()).unwrap();
    assert_eq!(result.breaks[0].reason, BreakReason::Unreachable);
    binary[8] = 255;
    assert!(MatchGraph::decode(&binary).is_err());
    assert!(MatchGraph::decode_transport(&binary).is_err());
}

fn reference(ranges: &[(&str, f64, f64, Direction)]) -> MatchResult {
    let intervals: Vec<_> = ranges
        .iter()
        .map(|(id, start, end, direction)| {
            json!({
                "gers_id":id,"between_start":start,"between_end":end,"direction":direction
            })
        })
        .collect();
    serde_json::from_value(json!({"release_id":"synthetic","intervals":intervals})).unwrap()
}

#[test]
fn bench_rewards_only_ordered_directional_overlap_and_is_invariant_to_splits() {
    let (graph, _) = chain(false);
    use Direction::{Backward, Forward};
    let truth = reference(&[("a", 0., 1., Forward), ("b", 0., 1., Forward)]);
    let reverse_order = reference(&[("b", 0., 1., Forward), ("a", 0., 1., Forward)]);
    let reverse_direction = reference(&[("a", 0., 1., Backward), ("b", 0., 1., Forward)]);
    let split = reference(&[
        ("a", 0., 0.6, Forward),
        ("a", 0.6, 1., Forward),
        ("b", 0., 1., Forward),
    ]);
    for predicted in [reverse_order, reverse_direction] {
        assert!((evaluate(&graph, &truth, &predicted).unwrap().f1 - 0.5).abs() < 1e-9);
    }
    assert!((evaluate(&graph, &truth, &split).unwrap().f1 - 1.0).abs() < 1e-9);
}

#[test]
fn bench_outputs_geojson_only_for_changed_routes() {
    let graph = parallel();
    let input = gps(&[[0.001, 0.], [0.003, 0.]], json!({}));
    let truth = reference(&[("ground", 0.25, 0.75, Direction::Forward)]);
    let baseline = Preset {
        ambiguity_margin: 0.0,
        ..preset()
    };
    let changed = bench_geojson(
        &graph,
        &input,
        &truth,
        &baseline,
        &preset(),
        &MatchOptions::default(),
    )
    .unwrap();
    assert_eq!(changed.diff["type"], "FeatureCollection");
    assert_eq!(changed.diff["features"].as_array().unwrap().len(), 2);
    assert_eq!(changed.candidate.ambiguous_share, 1.0);
    let same = bench_geojson(
        &graph,
        &input,
        &truth,
        &baseline,
        &baseline,
        &MatchOptions::default(),
    )
    .unwrap();
    assert!(same.diff["features"].as_array().unwrap().is_empty());
}
