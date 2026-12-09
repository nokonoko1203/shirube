//! Road routing over existing match tiles and a range-readable national backbone.

pub mod backbone;
pub mod hybrid;
mod local;
mod tile_graph;

use chrono::{DateTime, Datelike, Timelike};
use chrono_tz::Tz;
use overture_schema::valid_coord;
use serde::{Deserialize, Serialize};
use std::{error::Error, fmt};
use transport_ir::{Coord, GersInterval, LocalTime, TravelContext};

pub use local::{Endpoint, LocalConnection, local_connections, route_tiles};
pub use transport_ir::{Metric, RouteMode};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteRequest {
    pub origin: Coord,
    pub destination: Coord,
    #[serde(default)]
    pub mode: RouteMode,
    #[serde(default)]
    pub metric: Metric,
    pub departure_time: Option<String>,
    pub timezone: Option<String>,
}

impl RouteRequest {
    fn context(&self) -> Result<TravelContext, RouteError> {
        if !valid_coord(self.origin) || !valid_coord(self.destination) {
            return Err(RouteError::InvalidCoordinate);
        }
        let zone = self
            .timezone
            .as_deref()
            .map(str::parse::<Tz>)
            .transpose()
            .map_err(|_| RouteError::InvalidTimezone)?;
        let departure = self
            .departure_time
            .as_deref()
            .map(DateTime::parse_from_rfc3339)
            .transpose()
            .map_err(|_| RouteError::InvalidDepartureTime)?;
        let mut context = TravelContext::new(self.mode.into());
        context.local_time = departure.map(|instant| {
            let local = zone.map_or(instant.naive_local(), |zone| {
                instant.with_timezone(&zone).naive_local()
            });
            LocalTime {
                weekday: local.weekday().num_days_from_monday() as u8,
                minute: (local.hour() * 60 + local.minute()) as u16,
            }
        });
        Ok(context)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteError {
    InvalidCoordinate,
    InvalidDepartureTime,
    InvalidTimezone,
    NonAdjacentTiles,
    IncompatibleRelease,
    NoCandidate,
    Unreachable,
    Backbone(backbone::BackboneError),
}

impl fmt::Display for RouteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidCoordinate => "invalid WGS84 coordinate",
            Self::InvalidDepartureTime => "departure_time must be an RFC 3339 timestamp",
            Self::InvalidTimezone => "timezone must be an IANA timezone",
            Self::NonAdjacentTiles => "match tiles do not overlap",
            Self::IncompatibleRelease => "routing datasets use different releases",
            Self::NoCandidate => "no traversable road near an endpoint",
            Self::Unreachable => "no route between the endpoints",
            Self::Backbone(error) => error.0,
        })
    }
}

impl Error for RouteError {}

impl From<backbone::BackboneError> for RouteError {
    fn from(error: backbone::BackboneError) -> Self {
        Self::Backbone(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteStrategy {
    SingleTile,
    AdjacentTiles,
    BackboneHybrid,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum GeometryType {
    LineString,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteGeometry {
    #[serde(rename = "type")]
    pub kind: GeometryType,
    pub coordinates: Vec<Coord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteResult {
    pub geometry: RouteGeometry,
    pub distance_m: f64,
    pub duration_s: f64,
    pub mode: RouteMode,
    pub metric: Metric,
    pub strategy: RouteStrategy,
    pub intervals: Vec<GersInterval>,
    pub summary_roads: Vec<String>,
    pub access_unknown: bool,
}

#[derive(Debug, Default, Clone)]
pub struct RoutePiece {
    pub shape: Vec<Coord>,
    pub intervals: Vec<GersInterval>,
    pub summary_roads: Vec<String>,
    pub distance_m: f64,
    pub duration_s: f64,
    pub access_unknown: bool,
}

impl RoutePiece {
    pub fn append(&mut self, other: Self) {
        for point in other.shape {
            self.push_point(point);
        }
        for interval in other.intervals {
            self.push_interval(interval);
        }
        for name in other.summary_roads {
            self.push_road(name);
        }
        self.distance_m += other.distance_m;
        self.duration_s += other.duration_s;
        self.access_unknown |= other.access_unknown;
    }

    pub fn result(mut self, request: &RouteRequest, strategy: RouteStrategy) -> RouteResult {
        if self.shape.len() == 1 {
            self.shape.push(self.shape[0]);
        }
        RouteResult {
            geometry: RouteGeometry {
                kind: GeometryType::LineString,
                coordinates: self.shape,
            },
            distance_m: self.distance_m,
            duration_s: self.duration_s,
            mode: request.mode,
            metric: request.metric,
            strategy,
            intervals: self.intervals,
            summary_roads: self.summary_roads,
            access_unknown: self.access_unknown,
        }
    }

    fn push_point(&mut self, point: Coord) {
        if self.shape.last() != Some(&point) {
            self.shape.push(point);
        }
    }

    fn push_road(&mut self, name: String) {
        if !self.summary_roads.contains(&name) {
            self.summary_roads.push(name);
        }
    }

    fn push_interval(&mut self, interval: GersInterval) {
        use transport_ir::Direction::*;
        if let Some(previous) = self.intervals.last_mut()
            && previous.gers_id == interval.gers_id
            && previous.direction == interval.direction
        {
            let (end, start, next) = match interval.direction {
                Forward => (
                    &mut previous.between_end,
                    interval.between_start,
                    interval.between_end,
                ),
                Backward => (
                    &mut previous.between_start,
                    interval.between_end,
                    interval.between_start,
                ),
            };
            if (*end - start).abs() < 1e-8 {
                *end = next;
                return;
            }
        }
        self.intervals.push(interval);
    }
}
