use crate::{MatchGraph, MatchOptions, MatchResult, Preset, run_geojson};
use match_core::{GersInterval, MatchStatus};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    time::Instant,
};
use transport_ir::Direction;

#[derive(Debug, Serialize)]
pub struct BenchResult {
    pub baseline: BenchMetrics,
    pub candidate: BenchMetrics,
    pub diff: Value,
}

#[derive(Debug, Serialize)]
pub struct BenchMetrics {
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
    pub overlap_m: f64,
    pub truth_m: f64,
    pub confirmed_m: f64,
    pub unmatched_m: f64,
    pub excess_m: f64,
    pub ambiguous_share: f64,
    pub false_breaks: usize,
    pub missed_breaks: usize,
    pub expanded: usize,
    pub search_count: usize,
    pub cache_hit_share: f64,
    pub cutoff_share: f64,
    pub elapsed_ms: f64,
}

type Key<'a> = (&'a str, Direction);
type Span<'a> = (Key<'a>, f64, f64);

struct Atom<'a> {
    key: Key<'a>,
    start: f64,
    length: f64,
}

pub fn bench_geojson(
    graph: &MatchGraph,
    input: &str,
    truth: &MatchResult,
    baseline: &Preset,
    candidate: &Preset,
    options: &MatchOptions,
) -> Result<BenchResult, Box<dyn Error>> {
    let started = Instant::now();
    let baseline_run = run_geojson(graph, input, baseline, options)?;
    let baseline_ms = started.elapsed().as_secs_f64() * 1000.0;
    let started = Instant::now();
    let candidate_run = run_geojson(graph, input, candidate, options)?;
    let candidate_ms = started.elapsed().as_secs_f64() * 1000.0;

    let mut baseline_metrics = evaluate(graph, truth, &baseline_run)?;
    baseline_metrics.elapsed_ms = baseline_ms;
    let mut candidate_metrics = evaluate(graph, truth, &candidate_run)?;
    candidate_metrics.elapsed_ms = candidate_ms;
    let mut features = Vec::new();
    if changed(&baseline_run, &candidate_run) {
        for (label, run, preset) in [
            ("baseline", baseline_run, baseline),
            ("candidate", candidate_run, candidate),
        ] {
            let trace = if let Some(trace) = run.trace {
                Some(trace)
            } else {
                let mut trace_options = options.clone();
                trace_options.trace = true;
                run_geojson(graph, input, preset, &trace_options)?.trace
            };
            let terms: Vec<_> = trace
                .iter()
                .flat_map(|trace| trace.selected.iter().map(|leg| &leg.terms))
                .collect();
            features.push(json!({
                "type": "Feature",
                "geometry": run.geometry,
                "properties": {
                    "variant": label, "release_id": run.release_id, "intervals": run.intervals,
                    "breaks": run.breaks, "terms": terms,
                }
            }));
        }
    }
    Ok(BenchResult {
        baseline: baseline_metrics,
        candidate: candidate_metrics,
        diff: json!({"type": "FeatureCollection", "features": features}),
    })
}

fn changed(a: &MatchResult, b: &MatchResult) -> bool {
    a.geometry != b.geometry
        || a.breaks != b.breaks
        || a.intervals.len() != b.intervals.len()
        || a.intervals.iter().zip(&b.intervals).any(|(a, b)| {
            a.gers_id != b.gers_id
                || a.direction != b.direction
                || a.status != b.status
                || a.between_start != b.between_start
                || a.between_end != b.between_end
        })
}

pub fn evaluate(
    graph: &MatchGraph,
    truth: &MatchResult,
    predicted: &MatchResult,
) -> Result<BenchMetrics, Box<dyn Error>> {
    if truth.release_id != graph.release_id() || predicted.release_id != graph.release_id() {
        return Err("benchmark expects truth and predictions for the graph's release".into());
    }
    let lengths: BTreeMap<_, _> = graph
        .transport()
        .originals
        .iter()
        .map(|segment| (segment.gers_id.as_str(), segment.line.length()))
        .collect();
    let validate = |interval: &GersInterval| {
        lengths.contains_key(interval.gers_id.as_str())
            && (0.0..=1.0).contains(&interval.between_start)
            && (interval.between_start..=1.0).contains(&interval.between_end)
    };
    if !truth
        .intervals
        .iter()
        .chain(&predicted.intervals)
        .all(validate)
    {
        return Err("benchmark contains invalid GERS interval references".into());
    }

    let truth_spans = as_spans(&truth.intervals);
    let prediction_spans = as_spans(&predicted.intervals);
    let mut cuts: BTreeMap<Key<'_>, Vec<f64>> = BTreeMap::new();
    for &(key, start, end) in truth_spans.iter().chain(&prediction_spans) {
        cuts.entry(key).or_default().extend([start, end]);
    }
    for values in cuts.values_mut() {
        values.sort_by(f64::total_cmp);
        values.dedup();
    }
    let truth_tokens = atoms(&truth_spans, &cuts, &lengths);
    let prediction_tokens = atoms(&prediction_spans, &cuts, &lengths);
    let truth_m: f64 = truth_tokens.iter().map(|atom| atom.length).sum();
    let confirmed_m: f64 = prediction_tokens.iter().map(|atom| atom.length).sum();
    let ambiguous_m: f64 = predicted
        .intervals
        .iter()
        .filter(|interval| interval.status == MatchStatus::Ambiguous)
        .map(|interval| {
            (interval.between_end - interval.between_start) * lengths[interval.gers_id.as_str()]
        })
        .sum();
    let overlap_m = ordered_overlap(&truth_tokens, &prediction_tokens);
    let precision = ratio(overlap_m, confirmed_m);
    let recall = ratio(overlap_m, truth_m);
    let truth_breaks: BTreeSet<_> = truth.breaks.iter().map(|b| b.observation).collect();
    let predicted_breaks: BTreeSet<_> = predicted.breaks.iter().map(|b| b.observation).collect();
    Ok(BenchMetrics {
        precision,
        recall,
        f1: ratio(2.0 * precision * recall, precision + recall),
        overlap_m,
        truth_m,
        confirmed_m,
        unmatched_m: (truth_m - overlap_m).max(0.0),
        excess_m: (confirmed_m - overlap_m).max(0.0),
        ambiguous_share: ratio(ambiguous_m, confirmed_m + ambiguous_m),
        false_breaks: predicted_breaks.difference(&truth_breaks).count(),
        missed_breaks: truth_breaks.difference(&predicted_breaks).count(),
        expanded: predicted.expanded,
        search_count: predicted.searches,
        cache_hit_share: ratio(predicted.cache_hits as f64, predicted.searches as f64),
        cutoff_share: ratio(
            predicted.truncated_searches as f64,
            predicted.searches as f64,
        ),
        elapsed_ms: 0.0,
    })
}

fn as_spans(intervals: &[GersInterval]) -> Vec<Span<'_>> {
    intervals
        .iter()
        .filter(|interval| interval.status != MatchStatus::Ambiguous)
        .map(|interval| {
            (
                (interval.gers_id.as_str(), interval.direction),
                interval.between_start,
                interval.between_end,
            )
        })
        .collect()
}

fn ratio(top: f64, bottom: f64) -> f64 {
    if bottom > 0.0 { top / bottom } else { 0.0 }
}

/// Subdivide at both routes' endpoints, so one full-segment interval
/// can overlap several shorter intervals without counting length twice.
fn atoms<'a>(
    spans: &[Span<'a>],
    cuts: &BTreeMap<Key<'a>, Vec<f64>>,
    lengths: &BTreeMap<&str, f64>,
) -> Vec<Atom<'a>> {
    let mut out = Vec::new();
    for &(key, start, end) in spans {
        let boundaries = &cuts[&key];
        let left = boundaries.partition_point(|&value| value < start);
        let right = boundaries.partition_point(|&value| value <= end);
        let length = lengths[key.0];
        let atoms = boundaries[left..right].windows(2).map(|pair| Atom {
            key,
            start: pair[0],
            length: (pair[1] - pair[0]) * length,
        });
        match key.1 {
            Direction::Forward => out.extend(atoms),
            Direction::Backward => out.extend(atoms.rev()),
        }
    }
    out
}

fn ordered_overlap(truth: &[Atom<'_>], predicted: &[Atom<'_>]) -> f64 {
    let mut best = vec![0.0_f64; predicted.len() + 1];
    for left in truth {
        let mut diagonal = 0.0;
        for (j, right) in predicted.iter().enumerate() {
            let above = best[j + 1];
            best[j + 1] = above.max(best[j]);
            if left.key == right.key && left.start == right.start {
                best[j + 1] = best[j + 1].max(diagonal + left.length);
            }
            diagonal = above;
        }
    }
    best[predicted.len()]
}
