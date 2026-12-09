use super::WasmMatchEngine;
use route_core::backbone::{Backbone, HeaderPages, PREFIX_LEN, lookup_connector};
use route_core::hybrid::HybridRoute;
use route_core::{
    Endpoint, LocalConnection, RouteError, RouteRequest, local_connections, route_tiles,
};
use wasm_bindgen::prelude::*;

fn error(error: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&error.to_string())
}
fn input_error(error: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&format!("input: {error}"))
}
fn request(json: &str) -> Result<RouteRequest, JsValue> {
    serde_json::from_str(json).map_err(input_error)
}

#[wasm_bindgen]
impl WasmMatchEngine {
    pub fn route(&self, json: &str) -> Result<String, JsValue> {
        serde_json::to_string(
            &route_tiles(&self.inner.graph, None, &request(json)?).map_err(input_error)?,
        )
        .map_err(error)
    }
    pub fn route_adjacent(&self, other: &WasmMatchEngine, json: &str) -> Result<String, JsValue> {
        serde_json::to_string(
            &route_tiles(&self.inner.graph, Some(&other.inner.graph), &request(json)?)
                .map_err(input_error)?,
        )
        .map_err(error)
    }
}

#[wasm_bindgen]
pub struct WasmConnections {
    candidates: Vec<LocalConnection>,
}

#[wasm_bindgen]
pub struct WasmBackbone {
    archive: Backbone,
}

#[wasm_bindgen]
impl WasmBackbone {
    pub fn prefix_len() -> usize {
        PREFIX_LEN
    }
    pub fn header_len(prefix: &[u8]) -> Result<usize, JsValue> {
        Backbone::header_len(prefix).map_err(error)
    }
    #[wasm_bindgen(constructor)]
    pub fn new(header: Vec<u8>) -> Result<WasmBackbone, JsValue> {
        Ok(Self {
            archive: Backbone::open(header).map_err(error)?,
        })
    }
    pub fn release_id(&self) -> String {
        self.archive.release_id().into()
    }
    pub fn search(
        &self,
        start: &mut WasmConnections,
        end: &mut WasmConnections,
        json: &str,
    ) -> Result<WasmRoutePath, JsValue> {
        let path = HybridRoute::new(
            &self.archive,
            std::mem::take(&mut start.candidates),
            std::mem::take(&mut end.candidates),
            request(json)?,
        )
        .map_err(|err| match err {
            RouteError::Backbone(err) => error(err),
            err => input_error(err),
        })?;
        Ok(WasmRoutePath { path })
    }
}

#[wasm_bindgen]
pub struct WasmRoutePath {
    path: HybridRoute,
}
#[wasm_bindgen]
impl WasmRoutePath {
    pub fn ranges(&self) -> Result<String, JsValue> {
        serde_json::to_string(&self.path.ranges()).map_err(error)
    }
    pub fn supply(&mut self, index: usize, bytes: &[u8]) -> Result<(), JsValue> {
        self.path.supply(index, bytes).map_err(error)
    }
    pub fn finish(self) -> Result<String, JsValue> {
        serde_json::to_string(&self.path.finish().map_err(error)?).map_err(error)
    }
}

/// The connector index can be loaded separately while an OMG tile is resident.
#[wasm_bindgen]
pub struct WasmBackbonePorts {
    index: Vec<u8>,
    length: usize,
}
#[wasm_bindgen]
impl WasmBackbonePorts {
    pub fn range(prefix: &[u8]) -> Result<Vec<u32>, JsValue> {
        let (offset, length) = Backbone::connector_range(prefix).map_err(error)?;
        Ok(vec![offset as u32, length as u32])
    }
    #[wasm_bindgen(constructor)]
    pub fn new(length: usize) -> WasmBackbonePorts {
        Self {
            index: Vec::with_capacity(length),
            length,
        }
    }
    pub fn append(&mut self, chunk: &[u8]) -> Result<(), JsValue> {
        if chunk.len() > self.length - self.index.len() {
            return Err(error("invalid connector range"));
        }
        self.index.extend_from_slice(chunk);
        Ok(())
    }
    pub fn connections(
        &self,
        tile: &WasmMatchEngine,
        json: &str,
        destination: bool,
    ) -> Result<WasmConnections, JsValue> {
        if self.index.len() != self.length {
            return Err(error("incomplete connector index"));
        }
        let endpoint = if destination {
            Endpoint::Destination
        } else {
            Endpoint::Origin
        };
        Ok(WasmConnections {
            candidates: local_connections(
                &tile.inner.graph,
                |id| lookup_connector(&self.index, id),
                &request(json)?,
                endpoint,
            )
            .map_err(input_error)?,
        })
    }
}

/// Fill the resident topology progressively without allocating a second copy in JS.
#[wasm_bindgen]
pub struct WasmBackboneHeader {
    bytes: HeaderPages,
    length: usize,
}
#[wasm_bindgen]
impl WasmBackboneHeader {
    #[wasm_bindgen(constructor)]
    pub fn new(prefix: &[u8]) -> Result<WasmBackboneHeader, JsValue> {
        let length = Backbone::header_len(prefix).map_err(error)?;
        let mut bytes = HeaderPages::default();
        bytes.append(&prefix[..PREFIX_LEN]);
        Ok(Self { bytes, length })
    }
    pub fn append(&mut self, chunk: &[u8]) -> Result<(), JsValue> {
        if chunk.len() > self.length - self.bytes.len() {
            return Err(error("invalid backbone range"));
        }
        self.bytes.append(chunk);
        Ok(())
    }
    pub fn open(self) -> Result<WasmBackbone, JsValue> {
        Ok(WasmBackbone {
            archive: Backbone::open_pages(self.bytes).map_err(error)?,
        })
    }
}
