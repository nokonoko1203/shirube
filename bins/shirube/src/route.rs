use super::{CliError, Sources, parse_focus, write_json};
use clap::Subcommand;
use route_core::{Metric, RouteError, RouteMode, RouteRequest, RouteResult, route_tiles};
use serde::Deserialize;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Subcommand)]
pub enum Command {
    BuildBackbone {
        #[command(flatten)]
        sources: Sources,
        #[arg(long)]
        output: PathBuf,
    },
    Run {
        /// OMG tile file or directory containing manifest.json.
        #[arg(long)]
        omg: PathBuf,
        #[arg(long)]
        backbone: Option<PathBuf>,
        #[arg(long, value_parser = parse_focus, allow_hyphen_values = true)]
        from: [f64; 2],
        #[arg(long, value_parser = parse_focus, allow_hyphen_values = true)]
        to: [f64; 2],
        #[arg(long, default_value = "car", value_parser = parse_mode)]
        mode: RouteMode,
        #[arg(long, default_value = "fastest", value_parser = parse_metric)]
        metric: Metric,
        #[arg(long)]
        departure_time: Option<String>,
        #[arg(long)]
        timezone: Option<String>,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

fn parse_mode(value: &str) -> Result<RouteMode, String> {
    serde_json::from_value(value.into()).map_err(|e| e.to_string())
}
fn parse_metric(value: &str) -> Result<Metric, String> {
    serde_json::from_value(value.into()).map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct Tile {
    path: PathBuf,
    inner_bbox: [f64; 4],
    buffered_bbox: [f64; 4],
}
#[derive(Deserialize)]
struct Manifest {
    tiles: Vec<Tile>,
    release_id: String,
}

fn contains([w, s, e, n]: [f64; 4], [x, y]: [f64; 2]) -> bool {
    (w..=e).contains(&x) && (s..=n).contains(&y)
}

fn overlap([w, s, e, n]: [f64; 4], [x, y, u, v]: [f64; 4]) -> [f64; 2] {
    [e.min(u) - w.max(x), n.min(v) - s.max(y)]
}

enum LocalSearch {
    SingleTile,
    AdjacentTiles,
    BufferedTiles,
    Unavailable,
}

fn run(
    omg: &Path,
    backbone: Option<&Path>,
    request: &RouteRequest,
) -> Result<RouteResult, CliError> {
    let is_directory = omg.is_dir();
    let mut default_path = omg.with_file_name("route-backbone.org");
    if !is_directory
        && backbone.is_none()
        && !default_path.exists()
        && let Some(tile_dir) = omg
            .parent()
            .filter(|dir| dir.join("manifest.json").is_file())
    {
        default_path = tile_dir.with_file_name("route-backbone.org");
    }
    let backbone = backbone.unwrap_or(&default_path);
    if !is_directory {
        return route_selected(
            backbone,
            request,
            match_builder::read_graph(omg)?,
            LocalSearch::SingleTile,
            || Ok(match_builder::read_graph(omg)?),
        );
    }
    let manifest: Manifest = serde_json::from_slice(&fs::read(omg.join("manifest.json"))?)?;
    let tile_for = |point| {
        manifest
            .tiles
            .iter()
            .find(|tile| contains(tile.inner_bbox, point))
            .or_else(|| {
                manifest
                    .tiles
                    .iter()
                    .find(|tile| contains(tile.buffered_bbox, point))
            })
            .ok_or("coordinate is outside the tile manifest")
    };
    let a = tile_for(request.origin)?;
    let b = tile_for(request.destination)?;
    let load = |tile: &Tile| -> Result<_, CliError> {
        if !tile
            .path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return Err("invalid tile path".into());
        }
        let graph = match_builder::read_graph(omg.join(&tile.path))?;
        if graph.transport().release_id != manifest.release_id {
            return Err("tile release mismatch".into());
        }
        Ok(graph)
    };
    let local = if a.path == b.path {
        LocalSearch::SingleTile
    } else {
        let [x, y] = overlap(a.inner_bbox, b.inner_bbox);
        if x >= 0.0 && y >= 0.0 && (x > 0.0 || y > 0.0) {
            LocalSearch::AdjacentTiles
        } else {
            let [x, y] = overlap(a.buffered_bbox, b.buffered_bbox);
            if x >= 0.0 && y >= 0.0 {
                LocalSearch::BufferedTiles
            } else {
                LocalSearch::Unavailable
            }
        }
    };
    route_selected(backbone, request, load(a)?, local, || load(b))
}

fn route_selected(
    backbone: &Path,
    request: &RouteRequest,
    start: match_builder::MatchGraph,
    local: LocalSearch,
    load_end: impl Fn() -> Result<match_builder::MatchGraph, CliError>,
) -> Result<RouteResult, CliError> {
    let car = matches!(request.mode, RouteMode::Car);
    let result = match local {
        LocalSearch::SingleTile => route_tiles(&start, None, request),
        LocalSearch::AdjacentTiles => route_tiles(&start, Some(&load_end()?), request),
        LocalSearch::BufferedTiles if !car || !backbone.try_exists()? => {
            route_tiles(&start, Some(&load_end()?), request)
        }
        _ if car => return hybrid_route(backbone, request, start, load_end),
        _ => return Err("mode requires adjacent tiles".into()),
    };
    match result {
        Err(RouteError::Unreachable) if car && backbone.try_exists()? => {
            hybrid_route(backbone, request, start, load_end)
        }
        _ => Ok(result?),
    }
}

pub fn execute(command: Command) -> Result<(), CliError> {
    match command {
        Command::BuildBackbone { sources, output } => {
            route_builder::build_backbone(&sources.input, &sources.release_id, &output)
        }
        Command::Run {
            omg,
            backbone,
            from,
            to,
            mode,
            metric,
            departure_time,
            timezone,
            output,
        } => {
            let start = Instant::now();
            let request = RouteRequest {
                origin: from,
                destination: to,
                mode,
                metric,
                departure_time,
                timezone,
            };
            let mut result = serde_json::to_value(run(&omg, backbone.as_deref(), &request)?)?;
            result["duration_ms"] = (start.elapsed().as_secs_f64() * 1000.).into();
            write_json(&result, output.as_deref())
        }
    }
}

fn hybrid_route(
    path: &Path,
    request: &RouteRequest,
    start: match_builder::MatchGraph,
    load_end: impl FnOnce() -> Result<match_builder::MatchGraph, CliError>,
) -> Result<RouteResult, CliError> {
    use route_core::{
        Endpoint,
        backbone::{Backbone, PREFIX_LEN},
        hybrid::HybridRoute,
        local_connections,
    };
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path)?;
    let mut header = vec![0; PREFIX_LEN];
    file.read_exact(&mut header)?;
    let len = Backbone::header_len(&header)?;
    header.resize(len, 0);
    file.read_exact(&mut header[PREFIX_LEN..])?;
    let archive = Backbone::open(header)?;
    if start.transport().release_id != archive.release_id() {
        return Err("backbone release mismatch".into());
    }
    let origins = local_connections(
        &start,
        |id| archive.connector(id),
        request,
        Endpoint::Origin,
    )?;
    drop(start);
    let end = load_end()?;
    let destinations = local_connections(
        &end,
        |id| archive.connector(id),
        request,
        Endpoint::Destination,
    )?;
    drop(end);
    let mut route = HybridRoute::new(&archive, origins, destinations, request.clone())?;
    for block in route.ranges() {
        let mut bytes = vec![0; block.length as usize];
        file.seek(SeekFrom::Start(block.offset))?;
        file.read_exact(&mut bytes)?;
        route.supply(block.index, &bytes)?;
    }
    Ok(route.finish()?)
}
