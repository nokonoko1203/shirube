use clap::{Args, Parser, Subcommand, ValueEnum};
use geo_builder::{BuildOptions, Ogx, Profile};
use match_builder::{MatchOptions, Preset};
use overture_schema::{Attribution, Feature, ProhibitedTransition, read_fixtures};
mod route;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    io::{self, BufRead, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};
use transport_ir::Transport;

type CliError = Box<dyn Error>;

#[derive(Parser)]
#[command(version, about = "Overture Maps geocoding, routing and map matching")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build and query a geocoding index.
    #[command(subcommand)]
    Geo(Geo),
    /// Build a national backbone or find a route.
    #[command(subcommand)]
    Route(route::Command),
    /// Build a road graph, match a GeoJSON line, or compare presets.
    #[command(subcommand)]
    Match(Match),
}

#[derive(Args)]
struct Sources {
    /// Overture JSON or JSONL records. Repeat for multiple inputs.
    #[arg(long, required = true)]
    input: Vec<PathBuf>,
    /// Overture data release for this artifact.
    #[arg(long, value_parser = nonempty)]
    release_id: String,
}

impl Sources {
    fn read(&self) -> Result<Vec<Feature>, CliError> {
        let mut features = Vec::new();
        for path in &self.input {
            features.extend(read_fixtures(path).map_err(|err| -> CliError { err })?);
        }
        Ok(features)
    }
}

#[derive(ValueEnum, Clone, Copy)]
enum GeoProfile {
    Unified,
    Isolated,
}

#[derive(Subcommand)]
enum Geo {
    Build {
        #[command(flatten)]
        sources: Sources,
        #[arg(long, value_enum, default_value = "unified")]
        profile: GeoProfile,
        /// Country code used to choose between disputed administrative areas.
        #[arg(long)]
        perspective_country: Option<String>,
        /// Include only records from this country.
        #[arg(long)]
        country: Option<String>,
        /// Destination .ogx file.
        #[arg(long)]
        output: PathBuf,
    },
    /// Build a large OGX archive by streaming JSONL inputs with bounded memory.
    BuildStream {
        /// Division & division_area JSONL files (loaded first for spatial hierarchy and town dict).
        #[arg(long, required = true)]
        divisions: Vec<PathBuf>,
        /// Places & addresses JSONL files (streamed line-by-line).
        #[arg(long, required = true)]
        data: Vec<PathBuf>,
        /// Overture data release for this artifact.
        #[arg(long, value_parser = nonempty)]
        release_id: String,
        /// Country code used to choose between disputed administrative areas.
        #[arg(long)]
        perspective_country: Option<String>,
        /// Include only records from this country.
        #[arg(long)]
        country: Option<String>,
        /// Destination .ogx file.
        #[arg(long)]
        output: PathBuf,
    },
    Search {
        index: PathBuf,
        query: String,
        /// Location bias as LON,LAT in WGS84 degrees.
        #[arg(long, value_parser = parse_focus, allow_hyphen_values = true)]
        focus: Option<[f64; 2]>,
    },
    Autocomplete {
        index: PathBuf,
        query: String,
    },
}

#[derive(Args)]
struct MatchInput {
    graph: PathBuf,
    input: PathBuf,
    /// IANA timezone for evaluating local time conditions.
    #[arg(long)]
    timezone: Option<String>,
    /// Permit violations with a penalty for diagnostic runs.
    #[arg(long)]
    diagnostic_allow_violations: bool,
    /// Include candidate and cost details.
    #[arg(long)]
    trace: bool,
}

impl MatchInput {
    fn options(&self) -> MatchOptions {
        MatchOptions {
            diagnostic_allow_violations: self.diagnostic_allow_violations,
            trace: self.trace,
            timezone: self.timezone.clone(),
        }
    }
}

#[derive(Subcommand)]
enum Match {
    /// Read the transport counts from an OMG v2 tile.
    Inspect {
        tile: PathBuf,
        /// Write the original GERS IDs as a JSON array. Use - for stdout.
        #[arg(long)]
        emit_gers_ids: Option<PathBuf>,
        /// Compare source turn rules from JSONL. Use - for stdin.
        #[arg(long)]
        verify_turn_rules: Option<PathBuf>,
    },
    Build {
        #[command(flatten)]
        sources: Sources,
        /// Destination .omg file.
        #[arg(long)]
        output: PathBuf,
        /// Declared extract extent, in degrees, as WEST,SOUTH,EAST,NORTH.
        #[arg(long, value_parser = parse_bounds, allow_hyphen_values = true)]
        bounds: Option<[f64; 4]>,
    },
    Run {
        #[command(flatten)]
        input: MatchInput,
        #[arg(long)]
        preset: Option<PathBuf>,
        /// Destination JSON file. Defaults to stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    Bench {
        #[command(flatten)]
        input: MatchInput,
        /// Reference GERS intervals and geometry as match result JSON.
        #[arg(long)]
        truth: PathBuf,
        #[arg(long)]
        baseline: Option<PathBuf>,
        #[arg(long)]
        candidate: PathBuf,
        /// Destination GeoJSON for the differing line.
        #[arg(long)]
        diff: PathBuf,
    },
}

#[derive(Deserialize)]
struct SourceTurnRule {
    origin: String,
    position: usize,
    rule: ProhibitedTransition,
}

fn verify_turn_rules(
    transport: &Transport,
    input: impl BufRead,
) -> Result<Vec<serde_json::Value>, CliError> {
    let resolver = transport.turn_rule_resolver()?;
    let mut stored = BTreeMap::<_, Vec<_>>::new();
    for rule in &transport.restrictions {
        stored
            .entry(rule.edges.as_slice())
            .or_default()
            .push(&rule.when);
    }
    let mut results = Vec::new();
    for line in input.lines() {
        let SourceTurnRule {
            origin,
            position,
            rule,
        } = serde_json::from_str(&line?)?;
        let (expected, present) = if let Some(patterns) = resolver.resolve(&origin, &rule)? {
            let present = patterns
                .iter()
                .filter(|pattern| {
                    stored
                        .get(pattern.edges.as_slice())
                        .is_some_and(|conditions| conditions.contains(&&pattern.when))
                })
                .count();
            (patterns.len(), present)
        } else {
            (0, 0)
        };
        results.push(serde_json::json!({
            "origin": origin, "position": position, "expected": expected, "present": present,
        }));
    }
    Ok(results)
}

fn inspect_tile(tile: &Path, ids: Option<&Path>, rules: Option<&Path>) -> Result<(), CliError> {
    let transport = match_builder::MatchGraph::decode_transport(&fs::read(tile)?)?;
    if let Some(path) = ids {
        let ids: Vec<_> = transport
            .originals
            .iter()
            .map(|original| &original.gers_id)
            .collect();
        let mut output: Box<dyn Write> = if path == Path::new("-") {
            Box::new(io::stdout().lock())
        } else {
            Box::new(BufWriter::new(fs::File::create(path)?))
        };
        serde_json::to_writer(&mut output, &ids)?;
        writeln!(output)?;
        output.flush()?;
    }
    let mut counts = serde_json::json!({
        "release_id": transport.release_id,
        "node_count": transport.nodes.len(),
        "original_count": transport.originals.len(),
        "edge_count": transport.edges.len(),
        "access_rule_count": transport.edges.iter().map(|edge| edge.attributes.access_rules.len()).sum::<usize>(),
        "restriction_count": transport.restrictions.len(),
    });
    if let Some(path) = rules {
        let input: Box<dyn BufRead> = if path == Path::new("-") {
            Box::new(io::stdin().lock())
        } else {
            Box::new(BufReader::new(fs::File::open(path)?))
        };
        counts["turn_rules"] = serde_json::to_value(verify_turn_rules(&transport, input)?)?;
    }
    write_json(&counts, None)
}

fn nonempty(input: &str) -> Result<String, String> {
    if input.trim().is_empty() {
        return Err("release ID must not be empty".into());
    }
    Ok(input.to_owned())
}

fn parse_focus(input: &str) -> Result<[f64; 2], String> {
    let (lon, lat) = input.split_once(',').ok_or("expected LON,LAT")?;
    let point = [
        lon.trim().parse().map_err(|_| "invalid longitude")?,
        lat.trim().parse().map_err(|_| "invalid latitude")?,
    ];
    if !overture_schema::valid_coord(point) {
        return Err("invalid focus coordinates".into());
    }
    Ok(point)
}

fn parse_bounds(input: &str) -> Result<[f64; 4], String> {
    let values = input
        .split(',')
        .map(|value| value.trim().parse::<f64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "expected numbers as WEST,SOUTH,EAST,NORTH")?;
    let bounds @ [west, south, east, north]: [f64; 4] =
        values.try_into().map_err(|_| "expected four coordinates")?;
    if !overture_schema::valid_coord([west, south])
        || !overture_schema::valid_coord([east, north])
        || west >= east
        || south >= north
    {
        return Err("invalid extract extent".into());
    }
    Ok(bounds)
}

fn load_preset(path: Option<&Path>) -> Result<Preset, CliError> {
    match path {
        Some(path) => Preset::from_toml(&fs::read_to_string(path)?)
            .map_err(|err| format!("{}: {err}", path.display()).into()),
        None => Ok(Preset::default()),
    }
}

fn write_json(value: &impl Serialize, path: Option<&Path>) -> Result<(), CliError> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    match path {
        Some(path) => fs::write(path, bytes)?,
        None => io::stdout().lock().write_all(&bytes)?,
    }
    Ok(())
}

fn attribution_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".attribution.json");
    name.into()
}

fn execute(command: Command) -> Result<(), CliError> {
    match command {
        Command::Geo(Geo::Build {
            sources,
            profile,
            perspective_country,
            country,
            output,
        }) => {
            let profile = match profile {
                GeoProfile::Unified => Profile::Unified,
                GeoProfile::Isolated => Profile::Isolated,
            };
            let attribution = geo_builder::build_with_options(
                &output,
                &sources.read()?,
                &sources.release_id,
                BuildOptions {
                    profile,
                    perspective_country,
                    country_filter: country,
                },
            )?;
            write_json(&attribution, Some(&attribution_path(&output)))?;
        }
        Command::Geo(Geo::BuildStream {
            divisions,
            data,
            release_id,
            perspective_country,
            country,
            output,
        }) => {
            let attribution = geo_builder::build_streaming(
                &output,
                &divisions,
                &data,
                &release_id,
                BuildOptions {
                    profile: Profile::Unified,
                    perspective_country,
                    country_filter: country,
                },
            )?;
            write_json(&attribution, Some(&attribution_path(&output)))?;
        }
        Command::Geo(Geo::Search {
            index,
            query,
            focus,
        }) => {
            write_json(&Ogx::open(index)?.search_with_focus(&query, focus)?, None)?;
        }
        Command::Geo(Geo::Autocomplete { index, query }) => {
            write_json(&Ogx::open(index)?.autocomplete(&query)?, None)?;
        }
        Command::Route(command) => route::execute(command)?,
        Command::Match(Match::Inspect {
            tile,
            emit_gers_ids,
            verify_turn_rules,
        }) => {
            inspect_tile(
                &tile,
                emit_gers_ids.as_deref(),
                verify_turn_rules.as_deref(),
            )
            .map_err(|error| format!("{}: {error}", tile.display()))?;
        }
        Command::Match(Match::Build {
            sources,
            output,
            bounds,
        }) => {
            let features = sources.read()?;
            let transport = Transport::build(&sources.release_id, &features)?;
            let graph = match_builder::build(transport, bounds);
            match_builder::write_graph(&graph, &output)?;
            let road_sources = features.iter().filter(|feature| {
                matches!(feature, Feature::Connector(_))
                    || matches!(feature, Feature::Segment(segment) if segment.subtype == "road")
            });
            let attribution = Attribution::collect(&sources.release_id, road_sources);
            write_json(&attribution, Some(&attribution_path(&output)))?;
        }
        Command::Match(Match::Run {
            input,
            preset,
            output,
        }) => {
            let graph = match_builder::read_graph(&input.graph)?;
            let preset = load_preset(preset.as_deref())?;
            let result = match_builder::run_geojson(
                &graph,
                &fs::read_to_string(&input.input)?,
                &preset,
                &input.options(),
            )?;
            write_json(&result, output.as_deref())?;
        }
        Command::Match(Match::Bench {
            input,
            truth,
            baseline,
            candidate,
            diff,
        }) => {
            let graph = match_builder::read_graph(&input.graph)?;
            let truth = serde_json::from_slice(&fs::read(truth)?)?;
            let baseline = load_preset(baseline.as_deref())?;
            let candidate = load_preset(Some(&candidate))?;
            let evaluation = match_builder::bench_geojson(
                &graph,
                &fs::read_to_string(&input.input)?,
                &truth,
                &baseline,
                &candidate,
                &input.options(),
            )?;
            write_json(&evaluation.diff, Some(&diff))?;
            write_json(
                &serde_json::json!({
                    "baseline": evaluation.baseline, "candidate": evaluation.candidate,
                }),
                None,
            )?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match execute(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("shirube: {error}");
            ExitCode::FAILURE
        }
    }
}
