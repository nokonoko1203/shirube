use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn run(args: &[&str]) -> Vec<u8> {
    let output = Command::new(env!("CARGO_BIN_EXE_shirube"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn read_json(output: &[u8]) -> Value {
    serde_json::from_slice(output).unwrap()
}

fn argument(path: &Path) -> &str {
    path.to_str().unwrap()
}

struct Artifacts(PathBuf);

impl Artifacts {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let target = Path::new(env!("CARGO_BIN_EXE_shirube")).parent().unwrap();
        let output = target.join(format!("synthetic-{}-{stamp}", std::process::id()));
        fs::create_dir(&output).unwrap();
        Self(output)
    }
}

impl Drop for Artifacts {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn unified_cli_builds_and_queries_three_products() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let source = fixtures.join("overture.jsonl");
    let input = fixtures.join("line.geojson");
    let temp = Artifacts::new();
    let index = temp.0.join("geo.ogx");
    let backbone = temp.0.join("route-backbone.org");
    let graph = temp.0.join("match.omg");
    let result = temp.0.join("match.json");
    let diff = temp.0.join("diff.geojson");
    let preset = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../presets/tokyo_expressway.toml");

    run(&[
        "geo",
        "build",
        "--input",
        argument(&source),
        "--release-id",
        "synthetic",
        "--profile",
        "isolated",
        "--output",
        argument(&index),
    ]);
    let autocomplete = read_json(&run(&["geo", "autocomplete", argument(&index), "セン"]));
    assert!(autocomplete.to_string().contains("センター北三号店"));
    let search = read_json(&run(&[
        "geo",
        "search",
        argument(&index),
        "bakery",
        "--focus",
        "139.7015,35.6895",
    ]));
    assert!(search.to_string().contains("fixture-place"));

    run(&[
        "route",
        "build-backbone",
        "--input",
        argument(&source),
        "--release-id",
        "synthetic",
        "--output",
        argument(&backbone),
    ]);
    assert!(fs::metadata(&backbone).unwrap().len() > 0);
    let attribution =
        read_json(&fs::read(temp.0.join("route-backbone.org.attribution.json")).unwrap());
    assert_eq!(attribution["release_id"], "synthetic");
    assert_eq!(attribution["theme_licenses"]["transportation"], "ODbL-1.0");
    let sources = attribution["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0]["dataset"], "fixture-connectors");
    assert_eq!(sources[1]["dataset"], "fixture-roads");
    assert_eq!(sources[1]["license"], "ODbL-1.0");
    run(&[
        "match",
        "build",
        "--input",
        argument(&source),
        "--release-id",
        "synthetic",
        "--output",
        argument(&graph),
    ]);
    for mode in ["car", "bicycle", "foot"] {
        for metric in ["fastest", "shortest"] {
            let route = read_json(&run(&[
                "route",
                "run",
                "--omg",
                argument(&graph),
                "--backbone",
                argument(&backbone),
                "--from",
                "139.7003,35.6895",
                "--to",
                "139.7027,35.6895",
                "--mode",
                mode,
                "--metric",
                metric,
            ]));
            assert_eq!(route["strategy"], "single_tile");
            assert_eq!(route["intervals"][0]["gers_id"], "fixture-road");
            assert_eq!(route["mode"], mode);
            assert_eq!(route["metric"], metric);
            assert!(route["distance_m"].as_f64().unwrap() > 200.);
        }
    }
    run(&[
        "match",
        "run",
        argument(&graph),
        argument(&input),
        "--preset",
        argument(&preset),
        "--output",
        argument(&result),
    ]);
    let matched = read_json(&fs::read(&result).unwrap());
    assert_eq!(matched["release_id"], "synthetic");
    assert_eq!(matched["intervals"][0]["gers_id"], "fixture-road");
    assert_eq!(matched["intervals"][0]["direction"], "forward");

    let metrics = read_json(&run(&[
        "match",
        "bench",
        argument(&graph),
        argument(&input),
        "--truth",
        argument(&result),
        "--candidate",
        argument(&preset),
        "--diff",
        argument(&diff),
    ]));
    assert!(metrics["candidate"].is_object());
    assert_eq!(
        read_json(&fs::read(diff).unwrap())["type"],
        "FeatureCollection"
    );
}

#[test]
fn inspect_verifies_complete_partial_and_missing_turn_rules() {
    let temp = Artifacts::new();
    let source = temp.0.join("roads.jsonl");
    let graph = temp.0.join("tile.omg");
    let rules = temp.0.join("rules.jsonl");
    let ids = temp.0.join("ids.json");
    fs::write(
        &source,
        concat!(
            r#"{"type":"connector","id":"junction","geometry":{"type":"Point","coordinates":[0.001,0]}}"#,
            "\n",
            r#"{"type":"connector","id":"origin-start","geometry":{"type":"Point","coordinates":[0,0]}}"#,
            "\n",
            r#"{"type":"connector","id":"destination-end","geometry":{"type":"Point","coordinates":[0.001,0.001]}}"#,
            "\n",
            r#"{"type":"segment","id":"origin","subtype":"road","class":"residential","geometry":{"type":"LineString","coordinates":[[0,0],[0.002,0]]},"connectors":[{"connector_id":"origin-start","at":0.0},{"connector_id":"junction","at":0.5}],"prohibited_transitions":[{"sequence":[{"connector_id":"junction","segment_id":"destination"}],"final_heading":"forward","when":{"heading":"forward"}}]}"#,
            "\n",
            r#"{"type":"segment","id":"destination","subtype":"road","class":"residential","geometry":{"type":"LineString","coordinates":[[0.001,0],[0.001,0.001]]},"connectors":[{"connector_id":"junction","at":0.0},{"connector_id":"destination-end","at":1.0}]}"#,
            "\n"
        ),
    )
    .unwrap();
    run(&[
        "match",
        "build",
        "--input",
        argument(&source),
        "--release-id",
        "synthetic",
        "--output",
        argument(&graph),
    ]);
    fs::write(
        &rules,
        concat!(
            r#"{"origin":"origin","position":0,"rule":{"sequence":[{"connector_id":"junction","segment_id":"destination"}],"final_heading":"forward","when":{"heading":"forward"}}}"#,
            "\n",
            r#"{"origin":"origin","position":1,"rule":{"sequence":[{"connector_id":"junction","segment_id":"destination"}],"final_heading":"forward"}}"#,
            "\n",
            r#"{"origin":"origin","position":2,"rule":{"sequence":[{"connector_id":"junction","segment_id":"outside-tile"}],"final_heading":"forward"}}"#,
            "\n"
        ),
    )
    .unwrap();
    let counts = read_json(&run(&[
        "match",
        "inspect",
        argument(&graph),
        "--emit-gers-ids",
        argument(&ids),
        "--verify-turn-rules",
        argument(&rules),
    ]));
    assert_eq!(counts["release_id"], "synthetic");
    assert_eq!(counts["node_count"], 4);
    assert_eq!(counts["original_count"], 2);
    assert_eq!(counts["edge_count"], 3);
    assert_eq!(counts["access_rule_count"], 0);
    assert_eq!(counts["restriction_count"], 1);
    assert_eq!(
        read_json(&fs::read(ids).unwrap()),
        serde_json::json!(["destination", "origin"])
    );
    assert_eq!(
        counts["turn_rules"],
        serde_json::json!([
            {"origin":"origin","position":0,"expected":1,"present":1},
            {"origin":"origin","position":1,"expected":2,"present":1},
            {"origin":"origin","position":2,"expected":0,"present":0}
        ])
    );
}

#[test]
fn route_respects_restrictions_and_optimizes_the_selected_metric() {
    use serde_json::json;
    let files = Artifacts::new();
    let input = files.0.join("roads.json");
    let graph = files.0.join("roads.omg");
    let nodes = [
        ("a", [0., 0.]),
        ("b", [0.01, 0.]),
        ("c", [0.02, 0.]),
        ("d", [0.015, 0.01]),
    ];
    let mut rows: Vec<_> = nodes.iter().map(|(id,p)| json!({"type":"connector","id":id,"geometry":{"type":"Point","coordinates":p}})).collect();
    for (id, class, a, b) in [
        ("approach", "primary", 0, 1),
        ("exit", "service", 1, 2),
        ("detour1", "motorway", 1, 3),
        ("detour2", "motorway", 3, 2),
    ] {
        let mut road = json!({"type":"segment","id":id,"class":class,"subtype":"road","geometry":{"type":"LineString","coordinates":[nodes[a].1,nodes[b].1]},
        "connectors":[{"connector_id":nodes[a].0,"at":0},{"connector_id":nodes[b].0,"at":1}],
        "access_restrictions":[{"access_type":"denied","when":{"heading":"backward"}}]});
        if id == "approach" {
            road["prohibited_transitions"] = json!([{"sequence":[{"connector_id":"b","segment_id":"exit"}],"final_heading":"forward"}]);
        }
        rows.push(road);
    }
    fs::write(&input, serde_json::to_vec(&rows).unwrap()).unwrap();
    run(&[
        "match",
        "build",
        "--input",
        argument(&input),
        "--release-id",
        "test",
        "--output",
        argument(&graph),
    ]);
    // End on the detour beyond the fork. The approach is one-way in reverse.
    let route = read_json(&run(&[
        "route",
        "run",
        "--omg",
        argument(&graph),
        "--from",
        "0.001,0",
        "--to",
        "0.02,0",
    ]));
    let intervals = route["intervals"].as_array().unwrap();
    assert!(intervals.iter().any(|e| e["gers_id"] == "detour1"));
    assert!(!intervals.iter().any(|e| e["gers_id"] == "exit"));
    assert!(
        !Command::new(env!("CARGO_BIN_EXE_shirube"))
            .args([
                "route",
                "run",
                "--omg",
                argument(&graph),
                "--from",
                "0.009,0",
                "--to",
                "0.001,0"
            ])
            .output()
            .unwrap()
            .status
            .success()
    );

    // Starting at the junction allows the service road because the approach was not traversed.
    let from_junction = |mode, metric| {
        read_json(&run(&[
            "route",
            "run",
            "--omg",
            argument(&graph),
            "--from",
            "0.01,0",
            "--to",
            "0.02,0",
            "--mode",
            mode,
            "--metric",
            metric,
        ]))
    };
    let fastest = from_junction("car", "fastest");
    let shortest = from_junction("car", "shortest");
    assert_eq!(fastest["intervals"][0]["gers_id"], "detour1");
    assert_eq!(shortest["intervals"][0]["gers_id"], "exit");
    assert!(fastest["distance_m"].as_f64().unwrap() > shortest["distance_m"].as_f64().unwrap());
    assert!(fastest["duration_s"].as_f64().unwrap() < shortest["duration_s"].as_f64().unwrap());
    assert_eq!(
        from_junction("foot", "fastest")["intervals"][0]["gers_id"],
        "exit"
    );
}

#[test]
fn car_routes_use_the_backbone_for_diagonal_and_unreachable_local_routes() {
    use serde_json::json;

    let files = Artifacts::new();
    let tiles = files.0.join("match-tiles");
    fs::create_dir(&tiles).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let roads = fixtures.join("route-detour-local.jsonl");
    let bridge = fixtures.join("route-detour-bridge.jsonl");
    let backbone = files.0.join("route-backbone.org");
    let build = |product, action, output: &Path, with_bridge| {
        let mut args = vec![
            product,
            action,
            "--input",
            argument(&roads),
            "--release-id",
            "synthetic",
            "--output",
            argument(output),
        ];
        if with_bridge {
            args.extend(["--input", argument(&bridge)]);
        }
        run(&args);
    };
    build("route", "build-backbone", &backbone, true);
    let disconnected = tiles.join("disconnected.omg");
    let connected = tiles.join("connected.omg");
    build("match", "build", &disconnected, false);
    build("match", "build", &connected, true);
    let tile = |path, inner_bbox| {
        json!({
            "path": path,
            "inner_bbox": inner_bbox,
            "buffered_bbox": [0.98, 0.98, 1.04, 1.04],
        })
    };
    let write_manifest = |entries| {
        let manifest = json!({ "release_id": "synthetic", "tiles": entries });
        fs::write(tiles.join("manifest.json"), manifest.to_string()).unwrap();
    };
    let query = |mode, omg: &Path, backbone: Option<&Path>| {
        let mut args = vec![
            "route",
            "run",
            "--omg",
            argument(omg),
            "--from",
            "1.001,1.001",
            "--to",
            "1.019,1.015",
            "--mode",
            mode,
        ];
        if let Some(backbone) = backbone {
            args.extend(["--backbone", argument(backbone)]);
        }
        read_json(&run(&args))
    };
    let assert_hybrid = |result: Value| {
        assert_eq!(result["strategy"], "backbone_hybrid");
        assert!(
            result["intervals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|road| road["gers_id"] == "detour-bridge")
        );
    };

    write_manifest(vec![tile("disconnected.omg", [0.99, 0.99, 1.03, 1.03])]);
    assert_hybrid(query("car", &tiles, None));
    assert_hybrid(query("car", &disconnected, None));
    assert_hybrid(query("car", &disconnected, Some(&backbone)));
    let standalone = files.0.join("standalone.omg");
    fs::copy(&disconnected, &standalone).unwrap();
    assert_hybrid(query("car", &standalone, None));

    fs::copy(&disconnected, tiles.join("east.omg")).unwrap();
    write_manifest(vec![
        tile("disconnected.omg", [0.99, 0.99, 1.01, 1.02]),
        tile("east.omg", [1.01, 0.99, 1.03, 1.02]),
    ]);
    assert_hybrid(query("car", &tiles, None));

    fs::copy(&connected, tiles.join("east.omg")).unwrap();
    write_manifest(vec![
        tile("connected.omg", [0.99, 0.99, 1.01, 1.02]),
        tile("east.omg", [1.01, 0.99, 1.03, 1.02]),
    ]);
    assert_eq!(query("car", &tiles, None)["strategy"], "adjacent_tiles");

    write_manifest(vec![
        tile("connected.omg", [0.99, 0.99, 1.01, 1.01]),
        tile("east.omg", [1.01, 1.01, 1.03, 1.03]),
    ]);
    assert_hybrid(query("car", &tiles, None));
    assert_eq!(query("foot", &tiles, None)["strategy"], "adjacent_tiles");
    assert_eq!(
        query("car", &tiles, Some(&files.0.join("missing.org")))["strategy"],
        "adjacent_tiles"
    );
}
