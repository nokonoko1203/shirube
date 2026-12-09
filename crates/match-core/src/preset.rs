use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preset {
    pub candidate_radius_m: f64,
    pub max_candidates: usize,
    pub max_distance_m: f64,
    pub max_expansions: usize,
    /// Zero retains all reachable states.
    pub beam_width: usize,
    pub ambiguity_margin: f64,
    pub shape_step_m: f64,
    pub gps_gap_s: f64,
    pub gps_gap_m: f64,
    pub stop_radius_m: f64,
    pub stop_duration_s: f64,
    pub emission: EmissionWeights,
    pub transition: TransitionWeights,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmissionWeights {
    pub distance: f64,
    pub heading: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TransitionWeights {
    pub distance_difference: f64,
    pub segment_shape_diff: f64,
    pub road_class_speed_fit: f64,
}

impl Default for Preset {
    fn default() -> Self {
        Self {
            candidate_radius_m: 40.0,
            max_candidates: 12,
            max_distance_m: 2000.0,
            max_expansions: 10000,
            beam_width: 0,
            ambiguity_margin: 1.0,
            shape_step_m: 15.0,
            gps_gap_s: 30.0,
            gps_gap_m: 500.0,
            stop_radius_m: 5.0,
            stop_duration_s: 10.0,
            emission: EmissionWeights::default(),
            transition: TransitionWeights::default(),
        }
    }
}

impl Default for EmissionWeights {
    fn default() -> Self {
        Self {
            distance: 1.0,
            heading: 3.0,
        }
    }
}

impl Default for TransitionWeights {
    fn default() -> Self {
        Self {
            distance_difference: 0.1,
            segment_shape_diff: 1.0,
            road_class_speed_fit: 0.3,
        }
    }
}

impl Preset {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let preset: Self = toml::from_str(text).map_err(|error| error.to_string())?;
        preset.validate()?;
        Ok(preset)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (name, value, min, max) in [
            ("candidate_radius_m", self.candidate_radius_m, 0.01, 1_000.0),
            ("max_distance_m", self.max_distance_m, 0.01, 1_000_000.0),
            ("ambiguity_margin", self.ambiguity_margin, 0.0, 10_000.0),
            ("shape_step_m", self.shape_step_m, 1.0, 1_000.0),
            ("gps_gap_s", self.gps_gap_s, 1.0, 86_400.0),
            ("gps_gap_m", self.gps_gap_m, 1.0, 100_000.0),
            ("stop_radius_m", self.stop_radius_m, 0.0, 100.0),
            ("stop_duration_s", self.stop_duration_s, 1.0, 86_400.0),
            ("emission.distance", self.emission.distance, 0.0, 10_000.0),
            ("emission.heading", self.emission.heading, 0.0, 10_000.0),
            (
                "transition.distance_difference",
                self.transition.distance_difference,
                0.0,
                10_000.0,
            ),
            (
                "transition.segment_shape_diff",
                self.transition.segment_shape_diff,
                0.0,
                10_000.0,
            ),
            (
                "transition.road_class_speed_fit",
                self.transition.road_class_speed_fit,
                0.0,
                10_000.0,
            ),
        ] {
            if !(min..=max).contains(&value) {
                return Err(format!("{name} must be in {min}..={max}"));
            }
        }
        for (name, value, min, max) in [
            ("max_candidates", self.max_candidates, 1, 128),
            ("max_expansions", self.max_expansions, 1, 1_000_000),
            ("beam_width", self.beam_width, 0, 4096),
        ] {
            if !(min..=max).contains(&value) {
                return Err(format!("{name} must be in {min}..={max}"));
            }
        }
        Ok(())
    }
}
