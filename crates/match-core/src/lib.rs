mod archive;
mod graph;
mod observation;
mod preset;
mod solver;

pub use graph::{Automaton, BreakReason, MatchGraph, Position, Route, SearchOutcome, Traversal};
pub use observation::{
    Gap, InputKind, Observation, ObservationKind, ObservationLeg, ObservationSeq,
};
pub use preset::{EmissionWeights, Preset, TransitionWeights};
pub use solver::{
    Break, CandidateTrace, Competition, Cost, EmissionCostTerm, GersInterval, MatchGeometry,
    MatchOptions, MatchResult, MatchStatus, PathSolver, SelectedLeg, SolveProblem, Trace,
    TransitionCostTerm, TransitionInput, Viterbi, match_observations,
};

pub(crate) use transport_ir::great_circle_distance as great_circle;
