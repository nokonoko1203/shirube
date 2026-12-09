//! A national route retains only its selected local legs and geometry ranges.

use crate::backbone::{Backbone, BackboneError, BackboneGeometry, BlockRange};
use crate::{LocalConnection, RouteError, RoutePiece, RouteRequest, RouteResult, RouteStrategy};

pub struct HybridRoute {
    origin: RoutePiece,
    destination: RoutePiece,
    geometry: BackboneGeometry,
    request: RouteRequest,
}

impl HybridRoute {
    pub fn new(
        archive: &Backbone,
        mut starts: Vec<LocalConnection>,
        mut ends: Vec<LocalConnection>,
        request: RouteRequest,
    ) -> Result<Self, RouteError> {
        let costs = |connections: &[LocalConnection]| {
            connections
                .iter()
                .map(|leg| (leg.node, leg.cost))
                .collect::<Vec<_>>()
        };
        let path = archive
            .search(&costs(&starts), &costs(&ends), request.metric)?
            .ok_or(RouteError::Unreachable)?;
        let start = path.start;
        let end = path.end;
        Ok(Self {
            geometry: archive.geometry(path)?,
            origin: starts.swap_remove(start).piece,
            destination: ends.swap_remove(end).piece,
            request,
        })
    }

    pub fn ranges(&self) -> Vec<BlockRange> {
        self.geometry.ranges()
    }
    pub fn supply(&mut self, index: usize, bytes: &[u8]) -> Result<(), BackboneError> {
        self.geometry.supply(index, bytes)
    }
    pub fn finish(mut self) -> Result<RouteResult, BackboneError> {
        let middle = self.geometry.finish()?;
        self.origin.append(RoutePiece {
            shape: middle.shape,
            intervals: middle.intervals,
            distance_m: middle.distance_m,
            duration_s: middle.duration_s,
            summary_roads: middle.summary_roads,
            access_unknown: middle.access_unknown,
        });
        self.origin.append(self.destination);
        Ok(self
            .origin
            .result(&self.request, RouteStrategy::BackboneHybrid))
    }
}
