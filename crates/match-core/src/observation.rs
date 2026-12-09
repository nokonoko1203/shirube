use crate::{Preset, great_circle};
use chrono::DateTime;
use overture_schema::{Coord, Mode};
use serde::{Deserialize, Serialize};
use transport_ir::MeasuredLine;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    Gps,
    Geometry,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "source_kind", rename_all = "snake_case")]
pub enum ObservationKind {
    Measured,
    Resampled,
    Stop { dwell_s: f64 },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Observation {
    pub point: Coord,
    pub timestamp: Option<f64>,
    pub speed_mps: Option<f64>,
    pub heading_deg: Option<f64>,
    pub accuracy_m: Option<f64>,
    #[serde(flatten)]
    pub kind: ObservationKind,
}

impl Observation {
    pub(crate) fn departure(&self) -> Option<f64> {
        self.timestamp.map(|time| {
            time + match self.kind {
                ObservationKind::Stop { dwell_s } => dwell_s,
                _ => 0.0,
            }
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Gap {
    pub elapsed_s: Option<f64>,
    pub chord_m: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ObservationLeg {
    pub shape: Vec<Coord>,
    pub gap: Option<Gap>,
}

#[derive(Clone, Debug)]
pub struct ObservationSeq {
    pub kind: InputKind,
    pub mode: Mode,
    pub points: Vec<Observation>,
    pub legs: Vec<ObservationLeg>,
}

impl ObservationSeq {
    /// Parse a GeoJSON LineString, optionally wrapped in a Feature with observation attributes.
    pub fn from_geojson(input: &str, preset: &Preset) -> Result<Self, String> {
        preset.validate()?;
        let (coordinates, properties) =
            match serde_json::from_str::<GeoJson>(input).map_err(|err| err.to_string())? {
                GeoJson::Feature {
                    geometry: Line::LineString { coordinates },
                    properties,
                } => (coordinates, properties.unwrap_or_default()),
                GeoJson::LineString { coordinates } => (coordinates, Properties::default()),
            };
        let count = coordinates.len();
        let n_timestamps = properties.timestamps.as_ref().map(Vec::len);
        let n_speeds = properties.speeds.as_ref().map(Vec::len);
        let n_headings = properties.headings.as_ref().map(Vec::len);
        let n_accuracies = properties.accuracies.as_ref().map(Vec::len);
        for (name, size) in [
            ("timestamps", n_timestamps),
            ("speeds", n_speeds),
            ("headings", n_headings),
            ("accuracies", n_accuracies),
        ] {
            if size.is_some_and(|size| size != count) {
                return Err(format!("{name} must have {count} elements"));
            }
        }

        let implicit_kind = if [n_timestamps, n_speeds, n_headings, n_accuracies]
            .iter()
            .any(Option::is_some)
        {
            InputKind::Gps
        } else {
            InputKind::Geometry
        };
        let mode = properties.travel_mode.unwrap_or(Mode::Car);
        if !matches!(mode, Mode::Car | Mode::Foot | Mode::Bicycle) {
            return Err("travel_mode must be car, foot, or bicycle".to_owned());
        }
        let observed = if properties.input_kind.unwrap_or(implicit_kind) == InputKind::Geometry {
            Self::geometry(coordinates, mode, preset)?
        } else {
            let mut timestamps = properties
                .timestamps
                .into_iter()
                .flatten()
                .chain(std::iter::repeat_with(|| None));
            let mut speeds = properties
                .speeds
                .into_iter()
                .flatten()
                .chain(std::iter::repeat(None));
            let mut headings = properties
                .headings
                .into_iter()
                .flatten()
                .chain(std::iter::repeat(None));
            let mut accuracies = properties
                .accuracies
                .into_iter()
                .flatten()
                .chain(std::iter::repeat(None));
            let observed = coordinates
                .into_iter()
                .map(|point| {
                    Ok(Observation {
                        point,
                        timestamp: timestamps
                            .next()
                            .flatten()
                            .map(Timestamp::seconds)
                            .transpose()?,
                        speed_mps: speeds.next().flatten(),
                        heading_deg: headings.next().flatten(),
                        accuracy_m: accuracies.next().flatten(),
                        kind: ObservationKind::Measured,
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            Self::gps(observed, mode, preset)?
        };
        Ok(observed)
    }

    pub fn geometry(points: Vec<Coord>, mode: Mode, preset: &Preset) -> Result<Self, String> {
        validate_coordinates(points.iter().copied())?;
        let line = MeasuredLine::new(points).map_err(|error| error.to_string())?;
        let sample_count = (line.length() / preset.shape_step_m).ceil().max(1.0);
        if sample_count > 1_000_000.0 {
            return Err("geometry would produce more than one million resampled legs".into());
        }
        let sample_count = sample_count as usize;
        let fraction = |index: usize| index as f64 / sample_count as f64;
        let points = (0..=sample_count)
            .map(|index| Observation {
                point: line.point_at(fraction(index)),
                timestamp: None,
                speed_mps: None,
                heading_deg: None,
                accuracy_m: None,
                kind: ObservationKind::Resampled,
            })
            .collect();
        let legs = (0..sample_count)
            .map(|index| ObservationLeg {
                shape: line.slice(fraction(index), fraction(index + 1)),
                gap: None,
            })
            .collect();
        Ok(Self {
            kind: InputKind::Geometry,
            mode,
            points,
            legs,
        })
    }

    pub fn gps(
        mut measured: Vec<Observation>,
        mode: Mode,
        preset: &Preset,
    ) -> Result<Self, String> {
        validate_coordinates(measured.iter().map(|obs| obs.point))?;
        let mut last_known = None;
        for obs in &mut measured {
            if obs.timestamp.is_some_and(|value| {
                !value.is_finite() || last_known.is_some_and(|last| last > value)
            }) || obs.speed_mps.is_some_and(|v| !v.is_finite() || v < 0.0)
                || obs.heading_deg.is_some_and(|v| !(0.0..360.0).contains(&v))
                || obs.accuracy_m.is_some_and(|v| !v.is_finite() || v <= 0.0)
            {
                return Err(
                    "GPS attributes must have valid values and monotonic timestamps".into(),
                );
            }
            if obs.timestamp.is_some() {
                last_known = obs.timestamp;
            }
            obs.kind = ObservationKind::Measured;
        }
        let gap_at = |a: &Observation, b: &Observation| {
            let chord_m = great_circle(a.point, b.point);
            let elapsed_s = a.departure().zip(b.timestamp).map(|(a, b)| b - a);
            (elapsed_s.is_some_and(|s| s >= preset.gps_gap_s) || chord_m >= preset.gps_gap_m)
                .then_some(Gap { chord_m, elapsed_s })
        };
        let mut points = Vec::new();
        let mut legs = Vec::new();
        let mut i = 0;
        while i < measured.len() {
            let mut j = i + 1;
            while j < measured.len()
                && gap_at(&measured[j - 1], &measured[j]).is_none()
                && great_circle(measured[i].point, measured[j].point) <= preset.stop_radius_m
            {
                j += 1;
            }
            let dwell = measured[i]
                .timestamp
                .zip(measured[j - 1].timestamp)
                .map(|(a, b)| b - a);
            let mut obs = measured[i].clone();
            if let Some(dwell_s) = dwell.filter(|dwell| *dwell >= preset.stop_duration_s) {
                obs.kind = ObservationKind::Stop { dwell_s };
                obs.speed_mps = Some(0.0);
                obs.heading_deg = None;
            } else {
                j = i + 1;
            }
            if let Some(previous) = points.last() {
                let gap = gap_at(previous, &obs);
                legs.push(ObservationLeg {
                    shape: vec![previous.point, obs.point],
                    gap,
                });
            }
            points.push(obs);
            i = j;
        }
        Ok(Self {
            kind: InputKind::Gps,
            mode,
            points,
            legs,
        })
    }
}

fn validate_coordinates(points: impl Iterator<Item = Coord>) -> Result<(), String> {
    let mut first = None;
    let mut moves = false;
    for point in points {
        if !(-180.0..=180.0).contains(&point[0]) || !(-90.0..=90.0).contains(&point[1]) {
            return Err("coordinates must be finite WGS84 longitude and latitude".into());
        }
        let start = *first.get_or_insert(point);
        moves |= great_circle(start, point) > 1e-7;
    }
    if !moves {
        return Err("LineString must contain at least two distinct positions".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum GeoJson {
    Feature {
        geometry: Line,
        properties: Option<Properties>,
    },
    LineString {
        coordinates: Vec<Coord>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Line {
    LineString { coordinates: Vec<Coord> },
}

#[derive(Default, Deserialize)]
struct Properties {
    input_kind: Option<InputKind>,
    travel_mode: Option<Mode>,
    timestamps: Option<Vec<Option<Timestamp>>>,
    speeds: Option<Vec<Option<f64>>>,
    headings: Option<Vec<Option<f64>>>,
    accuracies: Option<Vec<Option<f64>>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Timestamp {
    Unix(f64),
    Iso(String),
}

impl Timestamp {
    fn seconds(self) -> Result<f64, String> {
        match self {
            Self::Unix(seconds) => Ok(seconds),
            Self::Iso(text) => DateTime::parse_from_rfc3339(&text)
                .map(|stamp| stamp.timestamp() as f64 + stamp.timestamp_subsec_nanos() as f64 / 1e9)
                .map_err(|_| {
                    "timestamp must be UNIX seconds or ISO 8601 with UTC offset".to_owned()
                }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn geojson_parses_bare_and_feature_geometry() {
        let preset = Preset::default();
        let line = json!({"type": "LineString", "coordinates": [[139.7, 35.6], [139.701, 35.6]]});
        for input in [line.clone(), json!({"type": "Feature", "geometry": line})] {
            let observations = ObservationSeq::from_geojson(&input.to_string(), &preset).unwrap();
            assert_eq!(observations.kind, InputKind::Geometry);
            assert_eq!(observations.mode, Mode::Car);
            assert_eq!(observations.points.len(), observations.legs.len() + 1);
        }
    }

    #[test]
    fn geojson_infers_gps_and_accepts_both_timestamp_formats() {
        let input = json!({
            "type": "Feature",
            "geometry": {"type": "LineString", "coordinates": [[139.7, 35.6], [139.701, 35.6]]},
            "properties": {
                "travel_mode": "bicycle",
                "timestamps": [1.5, "1970-01-01T00:00:02.250Z"],
                "speeds": [null, 3.0],
                "headings": [90.0, null],
                "accuracies": [4.0, 5.0]
            }
        });
        let observations =
            ObservationSeq::from_geojson(&input.to_string(), &Preset::default()).unwrap();
        assert_eq!(observations.kind, InputKind::Gps);
        assert_eq!(observations.mode, Mode::Bicycle);
        assert_eq!(observations.points.len(), observations.legs.len() + 1);
        assert_eq!(observations.points[0].timestamp, Some(1.5));
        assert_eq!(observations.points[1].timestamp, Some(2.25));
        assert_eq!(observations.points[1].speed_mps, Some(3.0));
    }

    #[test]
    fn geojson_rejects_invalid_attributes_coordinates_and_preset() {
        let valid_coords = json!([[139.7, 35.6], [139.701, 35.6]]);
        for (properties, coords, error) in [
            (
                json!({"speeds": [1]}),
                valid_coords.clone(),
                "speeds must have 2 elements",
            ),
            (
                json!({"travel_mode": "truck"}),
                valid_coords.clone(),
                "travel_mode must be car, foot, or bicycle",
            ),
            (
                json!({"timestamps": [0, "invalid"]}),
                valid_coords.clone(),
                "timestamp must be UNIX seconds or ISO 8601 with UTC offset",
            ),
            (
                json!(null),
                json!([[181, 35.6], [139.701, 35.6]]),
                "coordinates must be finite WGS84 longitude and latitude",
            ),
            (
                json!(null),
                json!([[139.7, 35.6]]),
                "LineString must contain at least two distinct positions",
            ),
            (
                json!(null),
                json!([]),
                "LineString must contain at least two distinct positions",
            ),
        ] {
            let input = json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": coords},
                "properties": properties
            });
            assert_eq!(
                ObservationSeq::from_geojson(&input.to_string(), &Preset::default()).unwrap_err(),
                error
            );
        }
        let preset = Preset {
            shape_step_m: 0.0,
            ..Preset::default()
        };
        let input = json!({"type": "LineString", "coordinates": valid_coords});
        assert_eq!(
            ObservationSeq::from_geojson(&input.to_string(), &preset).unwrap_err(),
            preset.validate().unwrap_err()
        );
    }
}
