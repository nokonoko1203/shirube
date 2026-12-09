mod bench;

pub use bench::{BenchMetrics, BenchResult, bench_geojson, evaluate};
pub use match_core::{MatchGraph, MatchOptions, MatchResult, Preset};

use match_core::{ObservationSeq, match_observations};
use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};
use transport_ir::Transport;

pub fn build(transport: Transport, bounds: Option<[f64; 4]>) -> MatchGraph {
    MatchGraph::new(transport, bounds)
}

pub fn write_graph(graph: &MatchGraph, path: impl AsRef<Path>) -> Result<(), Box<dyn Error>> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let path = path.as_ref();
    let mut name = path
        .file_name()
        .ok_or("graph path must name a file")?
        .to_os_string();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".tmp.{}.{sequence}", std::process::id()));
    let temporary = path.with_file_name(name);
    let bytes = graph.encode()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    Ok(result?)
}

pub fn read_graph(path: impl AsRef<Path>) -> Result<MatchGraph, Box<dyn Error>> {
    let bytes = fs::read(path)?;
    Ok(MatchGraph::decode(&bytes)?)
}

pub fn observations(input: &str, preset: &Preset) -> Result<ObservationSeq, Box<dyn Error>> {
    ObservationSeq::from_geojson(input, preset).map_err(Into::into)
}

pub fn run_geojson(
    graph: &MatchGraph,
    input: &str,
    preset: &Preset,
    options: &MatchOptions,
) -> Result<MatchResult, Box<dyn Error>> {
    Ok(match_observations(
        graph,
        &observations(input, preset)?,
        preset,
        options,
    )?)
}
