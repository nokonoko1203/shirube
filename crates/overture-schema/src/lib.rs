//! Typed fixture boundary for Overture Maps Schema v2.0.0.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::Path,
};

pub const SCHEMA_VERSION: &str = "2.0.0";
pub type Coord = [f64; 2];
pub type Between = [f64; 2];
pub type FixtureError = Box<dyn Error + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "coordinates")]
pub enum Geometry {
    Point(Coord),
    LineString(Vec<Coord>),
    MultiLineString(Vec<Vec<Coord>>),
    Polygon(Vec<Vec<Coord>>),
    MultiPolygon(Vec<Vec<Vec<Coord>>>),
}

pub fn valid_coord([lon, lat]: Coord) -> bool {
    (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat)
}

fn null_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    de: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub dataset: String,
    pub license: Option<String>,
    pub provider: Option<String>,
    pub resource: Option<String>,
    pub version: Option<String>,
    pub record_id: Option<String>,
    pub property: Option<String>,
    pub update_time: Option<String>,
    pub confidence: Option<f64>,
    pub between: Option<Between>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Common {
    pub id: String,
    pub geometry: Geometry,
    pub version: Option<u64>,
    pub bbox: Option<Bbox>,
    #[serde(default, deserialize_with = "null_default")]
    pub sources: Vec<Source>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bbox {
    pub xmin: f64,
    pub ymin: f64,
    pub xmax: f64,
    pub ymax: f64,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Names {
    pub primary: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub common: BTreeMap<String, String>,
    #[serde(default, deserialize_with = "null_default")]
    pub rules: Vec<NameRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NameRule {
    pub value: String,
    pub variant: String,
    pub language: Option<String>,
    pub perspectives: Option<Perspectives>,
    pub between: Option<Between>,
    pub side: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Place {
    #[serde(flatten)]
    pub common: Common,
    pub names: Option<Names>,
    pub basic_category: Option<String>,
    pub taxonomy: Option<Taxonomy>,
    pub operating_status: Option<String>,
    pub confidence: Option<f64>,
    pub brand: Option<Brand>,
    #[serde(default, deserialize_with = "null_default")]
    pub addresses: Vec<PlaceAddress>,
    #[serde(default, deserialize_with = "null_default")]
    pub phones: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub emails: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub websites: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub socials: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Taxonomy {
    pub primary: String,
    #[serde(default, deserialize_with = "null_default")]
    pub hierarchy: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub alternates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Brand {
    pub names: Option<Names>,
    pub wikidata: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaceAddress {
    pub freeform: Option<String>,
    pub locality: Option<String>,
    pub postcode: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Address {
    #[serde(flatten)]
    pub common: Common,
    pub country: String,
    pub number: Option<String>,
    pub postal_city: Option<String>,
    pub postcode: Option<String>,
    pub street: Option<String>,
    pub unit: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub address_levels: Vec<AddressLevel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddressLevel {
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Division {
    #[serde(flatten)]
    pub common: Common,
    pub class: Option<String>,
    pub local_type: Option<BTreeMap<String, String>>,
    pub perspectives: Option<Perspectives>,
    pub norms: Option<Value>,
    pub population: Option<u32>,
    pub wikidata: Option<String>,
    pub cartography: Option<Value>,
    #[serde(default, deserialize_with = "null_default")]
    pub capital_division_ids: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub capital_of_divisions: Vec<Value>,
    pub subtype: String,
    pub country: String,
    pub region: Option<String>,
    pub names: Option<Names>,
    pub parent_division_id: Option<String>,
    pub admin_level: Option<u32>,
    #[serde(default, deserialize_with = "null_default")]
    pub hierarchies: Vec<Vec<HierarchyEntry>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HierarchyEntry {
    pub division_id: String,
    pub name: Option<String>,
    pub subtype: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DivisionArea {
    #[serde(flatten)]
    pub common: Common,
    pub class: Option<String>,
    pub subtype: String,
    pub country: String,
    pub region: Option<String>,
    pub names: Option<Names>,
    pub division_id: String,
    pub admin_level: Option<u32>,
    pub is_land: Option<bool>,
    pub is_territorial: Option<bool>,
    pub perspectives: Option<Perspectives>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DivisionBoundary {
    #[serde(flatten)]
    pub common: Common,
    pub subtype: String,
    pub class: Option<String>,
    pub country: Option<String>,
    pub region: Option<String>,
    pub admin_level: Option<u32>,
    pub is_land: Option<bool>,
    pub is_territorial: Option<bool>,
    pub is_disputed: Option<bool>,
    pub division_ids: [String; 2],
    pub perspectives: Option<Perspectives>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Perspectives {
    #[serde(default, deserialize_with = "null_default")]
    pub accepted_by: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub disputed_by: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connector {
    #[serde(flatten)]
    pub common: Common,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    #[serde(flatten)]
    pub common: Common,
    pub subtype: String,
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub class: String,
    pub subclass: Option<String>,
    pub names: Option<Names>,
    pub connectors: Vec<ConnectorRef>,
    #[serde(default, deserialize_with = "null_default")]
    pub access_restrictions: Vec<AccessRule>,
    #[serde(default, deserialize_with = "null_default")]
    pub prohibited_transitions: Vec<ProhibitedTransition>,
    #[serde(default, deserialize_with = "null_default")]
    pub subclass_rules: Vec<Scoped<String>>,
    #[serde(default, deserialize_with = "null_default")]
    pub level_rules: Vec<Scoped<i32>>,
    #[serde(default, deserialize_with = "road_flags")]
    pub road_flags: Vec<FlagRule>,
    #[serde(default, deserialize_with = "road_flags")]
    pub rail_flags: Vec<FlagRule>,
    #[serde(default, deserialize_with = "null_default")]
    pub speed_limits: Vec<SpeedRule>,
    #[serde(default, deserialize_with = "null_default")]
    pub destinations: Vec<Value>,
    #[serde(default, deserialize_with = "null_default")]
    pub road_surface: Vec<Scoped<String>>,
    #[serde(default, deserialize_with = "null_default")]
    pub routes: Vec<Value>,
    #[serde(default, deserialize_with = "null_default")]
    pub width_rules: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectorRef {
    pub connector_id: String,
    pub at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scoped<T> {
    pub value: T,
    pub between: Option<Between>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlagRule {
    pub values: Vec<String>,
    pub between: Option<Between>,
}

fn road_flags<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<FlagRule>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Input {
        Scoped(Vec<FlagRule>),
        Flags(Vec<String>),
    }
    Ok(match Option::<Input>::deserialize(de)? {
        None => Vec::new(),
        Some(Input::Scoped(rules)) => rules,
        Some(Input::Flags(values)) => vec![FlagRule {
            values,
            between: None,
        }],
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Forward,
    Backward,
}

impl Direction {
    pub const BOTH: [Self; 2] = [Self::Forward, Self::Backward];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Car,
    Foot,
    Bicycle,
    Truck,
    Bus,
    Taxi,
    Motorcycle,
    Moped,
    Emergency,
    Wheelchair,
    Vehicle,
    MotorVehicle,
    Pedestrian,
    Motorcar,
    Hgv,
    Psv,
    Hov,
    Goods,
    Horse,
    Forestry,
    Agricultural,
    Delivery,
    Trailer,
    Caravan,
    Motorhome,
    Scooter,
    Other,
}

impl Mode {
    pub fn includes(self, actual: Self) -> bool {
        use Mode::*;
        self == actual
            || match self {
                Vehicle => !matches!(actual, Foot | Pedestrian | Wheelchair | Horse | Other),
                MotorVehicle => matches!(
                    actual,
                    Car | Motorcar
                        | Truck
                        | Hgv
                        | Bus
                        | Taxi
                        | Motorcycle
                        | Moped
                        | Emergency
                        | Psv
                        | Hov
                        | Goods
                        | Forestry
                        | Agricultural
                        | Delivery
                        | Trailer
                        | Caravan
                        | Motorhome
                        | MotorVehicle
                ),
                Pedestrian | Foot => matches!(actual, Pedestrian | Foot | Wheelchair),
                Psv => matches!(actual, Bus | Taxi),
                Truck | Hgv => matches!(actual, Truck | Hgv),
                Car | Motorcar => matches!(actual, Car | Motorcar),
                _ => false,
            }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    pub heading: Option<Direction>,
    pub during: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub mode: Vec<Mode>,
    #[serde(default, deserialize_with = "null_default")]
    pub using: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub recognized: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub vehicle: Vec<Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessType {
    Allowed,
    Denied,
    Designated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessRule {
    pub access_type: AccessType,
    pub between: Option<Between>,
    #[serde(default, deserialize_with = "null_default")]
    pub when: Condition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProhibitedTransition {
    pub sequence: Vec<TransitionEntry>,
    pub final_heading: Direction,
    pub between: Option<Between>,
    #[serde(default, deserialize_with = "null_default")]
    pub when: Condition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitionEntry {
    pub connector_id: String,
    pub segment_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeedRule {
    pub max_speed: Option<Speed>,
    pub min_speed: Option<Speed>,
    pub is_max_speed_variable: Option<bool>,
    pub between: Option<Between>,
    #[serde(default, deserialize_with = "null_default")]
    pub when: Condition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Speed {
    pub value: f64,
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Feature {
    Place(Place),
    Address(Address),
    Division(Division),
    DivisionArea(DivisionArea),
    DivisionBoundary(DivisionBoundary),
    Segment(Segment),
    Connector(Connector),
}

impl Feature {
    pub fn common(&self) -> &Common {
        match self {
            Self::Place(f) => &f.common,
            Self::Address(f) => &f.common,
            Self::Division(f) => &f.common,
            Self::DivisionArea(f) => &f.common,
            Self::DivisionBoundary(f) => &f.common,
            Self::Segment(f) => &f.common,
            Self::Connector(f) => &f.common,
        }
    }

    pub fn theme(&self) -> &'static str {
        match self {
            Self::Place(_) => "places",
            Self::Address(_) => "addresses",
            Self::Division(_) | Self::DivisionArea(_) | Self::DivisionBoundary(_) => "divisions",
            Self::Segment(_) | Self::Connector(_) => "transportation",
        }
    }
}

pub fn read_fixtures(path: impl AsRef<Path>) -> Result<Vec<Feature>, FixtureError> {
    let path = path.as_ref();
    parse_fixtures(&fs::read_to_string(path)?)
        .map_err(|err| format!("{}: {err}", path.display()).into())
}

pub fn parse_fixtures(input: &str) -> Result<Vec<Feature>, FixtureError> {
    match serde_json::from_str::<Value>(input) {
        Ok(Value::Array(rows)) => rows.into_iter().map(decode_feature).collect(),
        Ok(mut row) if row["type"] == "FeatureCollection" => {
            let rows: Vec<Value> = serde_json::from_value(row["features"].take())?;
            rows.into_iter().map(decode_feature).collect()
        }
        Ok(row) => Ok(vec![decode_feature(row)?]),
        Err(err) if err.is_eof() && !input.trim().is_empty() => Err(err.into()),
        Err(_) => input
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(i, line)| {
                let parsed = serde_json::from_str(line)
                    .map_err(FixtureError::from)
                    .and_then(decode_feature);
                parsed.map_err(|err| format!("line {}: {err}", i + 1).into())
            })
            .collect(),
    }
}

fn decode_feature(mut row: Value) -> Result<Feature, FixtureError> {
    if row["type"] == "Feature" {
        let mut properties = row["properties"].take();
        let fields = properties
            .as_object_mut()
            .ok_or("GeoJSON feature requires properties")?;
        fields.insert("geometry".into(), row["geometry"].take());
        if !fields.contains_key("id") {
            fields.insert("id".into(), row["id"].take());
        }
        row = properties;
    }
    let theme = row.get("theme").and_then(Value::as_str).map(str::to_owned);
    let feature: Feature = serde_json::from_value(row)?;
    if theme.as_deref().is_some_and(|name| name != feature.theme()) {
        return Err(format!(
            "{}: unexpected theme {}",
            feature.common().id,
            theme.unwrap()
        )
        .into());
    }
    let common = feature.common();
    let valid = match (&feature, &common.geometry) {
        (
            Feature::Place(_) | Feature::Address(_) | Feature::Division(_) | Feature::Connector(_),
            Geometry::Point(p),
        ) => valid_coord(*p),
        (Feature::Segment(segment), Geometry::LineString(line)) => {
            segment.connectors.len() >= 2
                && (segment.subtype != "road" || !segment.class.is_empty())
                && valid_line(line)
        }
        (Feature::DivisionArea(_), Geometry::Polygon(polygon)) => valid_polygon(polygon),
        (Feature::DivisionArea(_), Geometry::MultiPolygon(polygons)) => {
            !polygons.is_empty() && polygons.iter().all(|p| valid_polygon(p))
        }
        (Feature::DivisionBoundary(_), Geometry::LineString(line)) => valid_line(line),
        (Feature::DivisionBoundary(_), Geometry::MultiLineString(lines)) => {
            !lines.is_empty() && lines.iter().all(|p| valid_line(p))
        }
        _ => false,
    };
    if !valid || common.id.trim().is_empty() {
        return Err(format!("{}: invalid id, geometry, or connector count", common.id).into());
    }
    Ok(feature)
}

fn valid_line(line: &[Coord]) -> bool {
    line.len() >= 2 && line.iter().copied().all(valid_coord)
}

fn valid_polygon(rings: &[Vec<Coord>]) -> bool {
    !rings.is_empty()
        && rings
            .iter()
            .all(|ring| ring.len() >= 4 && ring.first() == ring.last() && valid_line(ring))
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AttributedSource {
    pub theme: String,
    pub dataset: String,
    pub license: Option<String>,
    pub provider: Option<String>,
    pub resource: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub release_id: String,
    pub schema_version: String,
    pub sources: Vec<AttributedSource>,
    pub theme_licenses: BTreeMap<String, String>,
}

impl Attribution {
    pub fn collect<'a>(release_id: &str, features: impl IntoIterator<Item = &'a Feature>) -> Self {
        let mut sources = BTreeSet::new();
        let mut theme_licenses = BTreeMap::new();
        for feature in features {
            let theme = feature.theme();
            let license = match theme {
                "divisions" | "transportation" => "ODbL-1.0",
                "places" => "CDLA-Permissive-2.0",
                _ => "source-dependent",
            };
            theme_licenses.insert(theme.into(), license.into());
            sources.extend(
                feature
                    .common()
                    .sources
                    .iter()
                    .map(|source| AttributedSource {
                        theme: theme.into(),
                        dataset: source.dataset.clone(),
                        license: source.license.clone(),
                        provider: source.provider.clone(),
                        resource: source.resource.clone(),
                        version: source.version.clone(),
                    }),
            );
        }
        Self {
            release_id: release_id.into(),
            schema_version: SCHEMA_VERSION.into(),
            sources: sources.into_iter().collect(),
            theme_licenses,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_geojson_and_jsonl_and_collects_unique_attribution() {
        let fixture = r#"{"type":"Feature","id":"p","geometry":{"type":"Point","coordinates":[139,35]},"properties":{"type":"place","theme":"places","taxonomy":{"primary":"cafe","alternates":["bakery"]},"confidence":null,"sources":[{"dataset":"Example","license":"CC0-1.0"}]}}"#;
        let rows = parse_fixtures(&format!("{fixture}\n{fixture}\n")).unwrap();
        let collection = parse_fixtures(&format!(
            r#"{{"type":"FeatureCollection","features":[{fixture}]}}"#
        ))
        .unwrap();
        assert_eq!(rows[0], collection[0]);
        let Feature::Place(place) = &rows[0] else {
            panic!("expected a place")
        };
        assert_eq!(place.taxonomy.as_ref().unwrap().alternates, ["bakery"]);
        assert_eq!(place.confidence, None);
        let attribution = Attribution::collect("test-release", &rows);
        assert_eq!(attribution.sources.len(), 1);
        assert_eq!(attribution.sources[0].license.as_deref(), Some("CC0-1.0"));
    }

    #[test]
    fn validates_required_final_heading_and_connector_count() {
        let bad = r#"{"type":"segment","id":"r","geometry":{"type":"LineString","coordinates":[[0,0],[1,1]]},"subtype":"road","class":"primary","connectors":[{"connector_id":"a"}]}"#;
        assert!(parse_fixtures(bad).is_err());
        assert!(
            serde_json::from_str::<ProhibitedTransition>(
                r#"{"sequence":[{"connector_id":"a","segment_id":"b"}]}"#
            )
            .is_err()
        );
        let variable: SpeedRule =
            serde_json::from_str(r#"{"max_speed":{"value":10,"unit":"km/h"}}"#).unwrap();
        assert_eq!(variable.is_max_speed_variable, None);
    }
}
