use crate::Edge;
use overture_schema::{AccessType, Condition, Direction, Mode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Allowed,
    Denied,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct LocalTime {
    /// Monday = 0, Sunday = 6.
    pub weekday: u8,
    pub minute: u16,
}

#[derive(Debug, Clone)]
pub struct TravelContext {
    pub mode: Mode,
    pub local_time: Option<LocalTime>,
    pub purpose: Option<String>,
    pub recognized: Option<String>,
}

impl TravelContext {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            local_time: None,
            purpose: None,
            recognized: None,
        }
    }
}

/// Returns None when the available travel context cannot establish applicability.
pub fn matches_condition(
    when: &Condition,
    context: &TravelContext,
    direction: Direction,
) -> Option<bool> {
    if when.heading.is_some_and(|h| h != direction)
        || !when.mode.is_empty() && !when.mode.iter().any(|m| m.includes(context.mode))
    {
        return Some(false);
    }
    let time = when
        .during
        .as_deref()
        .map(|hours| opening_hours_matches(hours, context.local_time));
    let purpose =
        (!when.using.is_empty()).then(|| context.purpose.as_ref().map(|p| when.using.contains(p)));
    let recognized = (!when.recognized.is_empty()).then(|| {
        context
            .recognized
            .as_ref()
            .map(|r| when.recognized.contains(r))
    });
    let scoped = [time, purpose, recognized].into_iter().flatten();
    if scoped.clone().any(|value| value == Some(false)) {
        Some(false)
    } else if scoped.into_iter().all(|v| v == Some(true))
        && when.vehicle.is_empty()
        && when.extra.is_empty()
    {
        Some(true)
    } else {
        None
    }
}

/// Supported subset of opening_hours: 24/7 or a single HH:MM-HH:MM
/// window, optionally preceded by a weekday or cyclic weekday range.
pub fn opening_hours_matches(input: &str, time: Option<LocalTime>) -> Option<bool> {
    if input.trim() == "24/7" {
        return Some(true);
    }
    let mut parts = input.split_whitespace();
    let first = parts.next()?;
    let second = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let (days, hours) = match second {
        Some(hours) => (Some(first), hours),
        None => (None, first),
    };
    let (start, end) = hours.split_once('-')?;
    let start = parse_clock(start)?;
    let end = parse_clock(end)?;
    if start == 1440 || start == end {
        return None;
    }
    let (day_start, day_end) = match days {
        Some(days) => {
            let (day_start, day_end) = days.split_once('-').unwrap_or((days, days));
            (parse_day(day_start)?, parse_day(day_end)?)
        }
        None => (0, 6),
    };
    let time = time?;
    let day_matches = |day| {
        if day_start <= day_end {
            (day_start..=day_end).contains(&day)
        } else {
            day >= day_start || day <= day_end
        }
    };
    let now = time.minute;
    Some(if end > start {
        day_matches(time.weekday) && (start..end).contains(&now)
    } else {
        day_matches(time.weekday) && now >= start
            || day_matches((time.weekday + 6) % 7) && now < end
    })
}

fn parse_clock(text: &str) -> Option<u16> {
    let (hour, minute) = text.split_once(':')?;
    if hour.len() != 2
        || minute.len() != 2
        || !text.bytes().all(|b| b == b':' || b.is_ascii_digit())
    {
        return None;
    }
    let hour = hour.parse::<u16>().ok()?;
    let minute = minute.parse::<u16>().ok()?;
    (minute < 60 && (hour < 24 || hour == 24 && minute == 0)).then_some(hour * 60 + minute)
}

fn parse_day(day: &str) -> Option<u8> {
    ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
        .iter()
        .position(|d| *d == day)
        .map(|i| i as u8)
}

impl Edge {
    pub fn default_access(&self, mode: Mode) -> Access {
        use Mode::*;
        let pedestrian = Foot.includes(mode);
        let non_motorized = pedestrian || matches!(mode, Bicycle | Horse);
        let blocked = self.attributes.flags.contains("is_under_construction")
            || self.attributes.flags.contains("is_disused")
            || self.attributes.flags.contains("is_abandoned");
        let allowed = !blocked
            && match self.attributes.class.as_str() {
                "motorway" => !non_motorized,
                "footway" | "pedestrian" | "steps" => pedestrian,
                "cycleway" => mode == Bicycle,
                "bridleway" => mode == Horse,
                "path" => non_motorized,
                "busway" => mode == Bus,
                "construction" | "abandoned" => false,
                _ => true,
            };
        if allowed {
            Access::Allowed
        } else {
            Access::Denied
        }
    }

    pub fn access(&self, context: &TravelContext, direction: Direction) -> Access {
        self.attributes.access_rules.iter().fold(
            self.default_access(context.mode),
            |current, rule| {
                let effect = match rule.access_type {
                    AccessType::Allowed | AccessType::Designated => Access::Allowed,
                    AccessType::Denied => Access::Denied,
                };
                match matches_condition(&rule.when, context, direction) {
                    Some(true) => effect,
                    Some(false) => current,
                    None if effect == current => current,
                    None => Access::Unknown,
                }
            },
        )
    }
}
