use geographiclib_rs::{DirectGeodesic, Geodesic, InverseGeodesic};
use overture_schema::{Coord, valid_coord};
use serde::{Deserialize, Serialize};

fn inverse(a: Coord, b: Coord) -> (f64, f64) {
    let (metres, bearing, _, _): (f64, f64, f64, f64) =
        Geodesic::wgs84().inverse(a[1], a[0], b[1], b[0]);
    (metres, bearing)
}

pub fn distance(a: Coord, b: Coord) -> f64 {
    Geodesic::wgs84().inverse(a[1], a[0], b[1], b[0])
}

pub fn azimuth(a: Coord, b: Coord) -> f64 {
    inverse(a, b).1.rem_euclid(360.0)
}

fn direct(a: Coord, azimuth: f64, metres: f64) -> Coord {
    let (lat, lon): (f64, f64) = Geodesic::wgs84().direct(a[1], a[0], azimuth, metres);
    [lon, lat]
}

pub fn interpolate(a: Coord, b: Coord, fraction: f64) -> Coord {
    match fraction {
        0.0 => a,
        1.0 => b,
        _ => {
            let (length, bearing) = inverse(a, b);
            direct(a, bearing, length * fraction)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeasuredLine {
    points: Vec<Coord>,
    cumulative: Vec<f64>,
    bearings: Vec<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct Projection {
    pub fraction: f64,
    pub point: Coord,
    pub distance: f64,
}

impl MeasuredLine {
    pub fn new(points: Vec<Coord>) -> Result<Self, &'static str> {
        if !points.iter().copied().all(valid_coord) {
            return Err("invalid WGS84 coordinate");
        }
        if points.len() < 2 {
            return Err("expected a line with positive length");
        }
        let mut cumulative = vec![0.0];
        let mut bearings = Vec::with_capacity(points.len() - 1);
        for pair in points.windows(2) {
            let (length, bearing) = inverse(pair[0], pair[1]);
            cumulative.push(cumulative.last().unwrap() + length);
            bearings.push(bearing);
        }
        let line = Self {
            points,
            cumulative,
            bearings,
        };
        if line.length() == 0.0 {
            return Err("expected a line with positive length");
        }
        Ok(line)
    }

    pub fn is_valid(&self) -> bool {
        self.points.len() >= 2
            && self.points.len() == self.cumulative.len()
            && self.points.len() - 1 == self.bearings.len()
            && self.cumulative[0] == 0.0
            && self.length() > 0.0
            && self.points.iter().copied().all(valid_coord)
            && self
                .cumulative
                .windows(2)
                .all(|pair| pair[1].is_finite() && pair[1] >= pair[0])
            && self.bearings.iter().all(|bearing| bearing.is_finite())
    }

    pub fn vertices(&self) -> &[Coord] {
        &self.points
    }

    pub fn cumulative(&self) -> &[f64] {
        &self.cumulative
    }

    pub fn length(&self) -> f64 {
        *self.cumulative.last().unwrap()
    }

    pub fn point_at(&self, fraction: f64) -> Coord {
        if fraction <= 0.0 {
            return self.points[0];
        }
        if fraction >= 1.0 {
            return *self.points.last().unwrap();
        }
        let length = self.length();
        match self
            .cumulative
            .binary_search_by(|x| (x / length).total_cmp(&fraction))
        {
            Ok(i) => self.points[i],
            Err(i) => self.point_on_span(i - 1, fraction * length),
        }
    }

    fn point_on_span(&self, index: usize, metres: f64) -> Coord {
        direct(
            self.points[index],
            self.bearings[index],
            metres - self.cumulative[index],
        )
    }

    pub fn slice(&self, start: f64, end: f64) -> Vec<Coord> {
        let low = start.min(end);
        let high = start.max(end);
        let length = self.length();
        let first = self.cumulative.partition_point(|&s| s / length <= low);
        let last = self.cumulative.partition_point(|&s| s / length < high);
        let mut points = vec![self.point_at(low)];
        if first < last {
            points.extend_from_slice(&self.points[first..last]);
        }
        points.push(self.point_at(high));
        if start > end {
            points.reverse();
        }
        points
    }

    /// Returns distinct local minima in the bounded original shape, nearest first.
    pub fn project_range(&self, query: Coord, start: f64, end: f64) -> Vec<Projection> {
        const PRECISION: f64 = 0.0001;
        let lo = self.length() * start;
        let hi = self.length() * end;
        let first = self
            .cumulative
            .partition_point(|&s| s <= lo)
            .saturating_sub(1);
        let mut minima = vec![lo, hi];
        for index in first..self.bearings.len() {
            let begin = self.cumulative[index].max(lo);
            let finish = self.cumulative[index + 1].min(hi);
            if begin >= hi {
                break;
            }
            if begin >= finish {
                continue;
            }
            // Short spans admit a single nearby minimum. Subdivide long arcs so
            // that a far-side maximum cannot hide an endpoint minimum.
            let count = ((finish - begin) / 1_000_000.0).ceil() as u32;
            for step in 0..count {
                let left = begin + (finish - begin) * f64::from(step) / f64::from(count);
                let right = begin + (finish - begin) * f64::from(step + 1) / f64::from(count);
                let measure = |s| distance(query, self.point_on_span(index, s));
                let nearest = minimize(left, right, measure, PRECISION);
                minima.extend([left, nearest, right]);
            }
        }
        minima.sort_by(f64::total_cmp);
        let distance_at = |s| distance(query, self.point_at(s / self.length()));
        let mut projections: Vec<Projection> = Vec::new();
        for s in minima {
            let before = (s - 0.005).max(lo);
            let after = (s + 0.005).min(hi);
            let point = self.point_at(s / self.length());
            let error = distance(query, point);
            if error > distance_at(before) + 1e-10 || error > distance_at(after) + 1e-10 {
                continue;
            }
            let projection = Projection {
                fraction: s / self.length(),
                point,
                distance: error,
            };
            if let Some(last) = projections.last_mut()
                && s - last.fraction * self.length() <= PRECISION * 2.0
            {
                if projection.distance < last.distance {
                    *last = projection;
                }
            } else {
                projections.push(projection);
            }
        }
        projections.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        projections
    }
}

fn minimize(mut lo: f64, mut hi: f64, f: impl Fn(f64) -> f64, tolerance: f64) -> f64 {
    const RATIO: f64 = 0.618_033_988_749_894_9;
    let mut left = hi - (hi - lo) * RATIO;
    let mut right = lo + (hi - lo) * RATIO;
    let mut low = f(left);
    let mut high = f(right);
    while hi - lo > tolerance {
        if low <= high {
            hi = right;
            right = left;
            high = low;
            left = hi - (hi - lo) * RATIO;
            low = f(left);
        } else {
            lo = left;
            left = right;
            low = high;
            right = lo + (hi - lo) * RATIO;
            high = f(right);
        }
    }
    (lo + hi) / 2.0
}

pub fn great_circle_distance(a: Coord, b: Coord) -> f64 {
    let dlat = (b[1] - a[1]).to_radians() / 2.0;
    let dlon = (b[0] - a[0]).to_radians() / 2.0;
    let hav =
        dlat.sin().powi(2) + a[1].to_radians().cos() * b[1].to_radians().cos() * dlon.sin().powi(2);
    2.0 * 6_371_008.8 * hav.clamp(0.0, 1.0).sqrt().asin()
}
