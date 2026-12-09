use crate::{Access, Direction, Edge, Mode, TravelContext, matches_condition};
use serde::{Deserialize, Serialize};
use std::ops::AddAssign;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteMode {
    #[default]
    Car,
    Bicycle,
    Foot,
}

impl RouteMode {
    pub fn max_speed_kmh(self) -> f64 {
        match self {
            Self::Car => 120.0,
            Self::Bicycle => 15.0,
            Self::Foot => 4.8,
        }
    }
}

impl From<RouteMode> for Mode {
    fn from(value: RouteMode) -> Self {
        match value {
            RouteMode::Car => Mode::Car,
            RouteMode::Bicycle => Mode::Bicycle,
            RouteMode::Foot => Mode::Foot,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    #[default]
    Fastest,
    Shortest,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct EdgeCost {
    pub distance_m: f64,
    pub duration_s: f64,
    pub penalty_s: f64,
    pub access_unknown: bool,
}

impl EdgeCost {
    pub fn value(self, metric: Metric) -> f64 {
        match metric {
            Metric::Fastest => self.duration_s + self.penalty_s,
            Metric::Shortest => self.distance_m,
        }
    }
}

impl AddAssign for EdgeCost {
    fn add_assign(&mut self, other: Self) {
        self.distance_m += other.distance_m;
        self.duration_s += other.duration_s;
        self.penalty_s += other.penalty_s;
        self.access_unknown |= other.access_unknown;
    }
}

impl Edge {
    pub fn route_entry_penalty(&self, mode: Mode) -> f64 {
        if mode == Mode::Car
            && matches!(
                self.attributes.class.as_str(),
                "service" | "living_street" | "track"
            )
        {
            8.0
        } else {
            0.0
        }
    }

    pub fn route_cost(
        &self,
        context: &TravelContext,
        direction: Direction,
        distance_m: f64,
        entering: bool,
    ) -> Option<EdgeCost> {
        let access = self.access(context, direction);
        if access == Access::Denied {
            return None;
        }
        let class = self.attributes.class.as_str();
        let speed_kmh = match context.mode {
            Mode::Car => self.car_speed(context, direction),
            Mode::Bicycle => match class {
                "motorway" | "steps" => return None,
                "footway" | "pedestrian" | "track" => 10.0,
                _ if self.attributes.surface.as_deref().is_some_and(unpaved) => 10.0,
                _ => 15.0,
            },
            Mode::Foot => match class {
                "motorway" => return None,
                "steps" => 3.0,
                _ => 4.8,
            },
            _ => return None,
        };
        Some(EdgeCost {
            distance_m,
            duration_s: distance_m * 3.6 / speed_kmh,
            penalty_s: if entering && distance_m > 0.0 {
                self.route_entry_penalty(context.mode)
            } else {
                0.0
            },
            access_unknown: access == Access::Unknown,
        })
    }

    fn car_speed(&self, context: &TravelContext, direction: Direction) -> f64 {
        let class = self.attributes.class.as_str();
        let factor = if class == "motorway" { 0.95 } else { 0.85 };
        let limit = self
            .attributes
            .speeds
            .iter()
            .filter(|rule| matches_condition(&rule.when, context, direction) == Some(true))
            .filter_map(|rule| rule.max_speed.as_ref())
            .filter_map(|speed| {
                let kmh = match speed.unit.as_str() {
                    "km/h" | "kph" => speed.value,
                    "mph" => speed.value * 1.60934,
                    _ => return None,
                };
                (kmh.is_finite() && kmh > 0.0).then_some(kmh)
            })
            .reduce(f64::min);
        if let Some(kmh) = limit {
            return (kmh * factor).clamp(5.0, RouteMode::Car.max_speed_kmh());
        }
        let link = self.attributes.subclass.as_deref() == Some("link");
        match (class, link) {
            ("motorway", false) => 80.0,
            ("motorway", true) | ("primary", false) => 45.0,
            ("trunk", false) => 55.0,
            ("trunk", true) => 35.0,
            ("primary", true) | ("tertiary", false) => 30.0,
            ("secondary", false) => 38.0,
            ("secondary", true) => 28.0,
            ("tertiary", true) | ("unclassified", _) => 25.0,
            ("living_street" | "service", _) => 15.0,
            ("track", _) => 12.0,
            _ => 20.0,
        }
    }
}

fn unpaved(surface: &str) -> bool {
    matches!(
        surface,
        "unpaved"
            | "gravel"
            | "fine_gravel"
            | "dirt"
            | "ground"
            | "earth"
            | "sand"
            | "grass"
            | "mud"
            | "compacted"
            | "pebblestone"
    )
}
