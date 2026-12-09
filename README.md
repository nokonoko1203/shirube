# shirube

[English](README.md) | [日本語](README.ja.md)

A serverless, DB-less Rust CLI for geocoding, routing, and map matching on [Overture Maps](https://overturemaps.org/) data.

**Live demo (Japan extract):** https://shirube.nokonoko1203.com/

## Features

- **Geocoding & place search (`shirube geo`)**: Builds a single immutable archive (`.ogx`) from Overture `divisions`, `addresses`, and `places` for forward search, autocomplete, and location-biased category search. Supports bounded-memory streaming builds (`build-stream`) for large regions.
- **Routing (`shirube route`)**: Computes fastest or shortest routes over road graph tiles (`.omg`) and an optional backbone archive (`.org`) for car, bicycle, and foot travel, respecting access and turn restrictions.
- **Map matching (`shirube match`)**: Builds road topology graphs (`.omg`) and snaps input GeoJSON `LineString` tracks to the Overture road network, returning matched geometry and directed GERS segment intervals.

## Install

Prebuilt binaries for macOS (Apple Silicon / Intel), Linux (`x86_64` / `aarch64`), and Windows (`x86_64`) are published on [GitHub Releases](https://github.com/nokonoko1203/shirube/releases).

**macOS / Linux:**

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/nokonoko1203/shirube/releases/latest/download/shirube-installer.sh | sh
```

**Windows (PowerShell):**

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/nokonoko1203/shirube/releases/latest/download/shirube-installer.ps1 | iex"
```

**Via Cargo (requires Rust Edition 2024):**

```sh
cargo install --git https://github.com/nokonoko1203/shirube shirube
```

<details>
<summary>Build from source</summary>

```sh
cargo test --workspace
cargo build --release -p shirube
```

The binary is written to `target/release/shirube`.

</details>

## Quickstart (Synthetic Fixtures)

You can test every subcommand without downloading external data using the bundled fixtures (`bins/shirube/tests/fixtures/overture.jsonl` and `line.geojson`). Inputs accept Overture Schema v2.0.0 records as JSON, JSONL, or GeoJSON `FeatureCollection` (WGS84 `[lon, lat]`).

```sh
BIN=target/release/shirube
INPUT=bins/shirube/tests/fixtures/overture.jsonl
LINE=bins/shirube/tests/fixtures/line.geojson

# 1. Geocoding & place search
"$BIN" geo build --input "$INPUT" --release-id synthetic --output target/example.ogx
"$BIN" geo autocomplete target/example.ogx セン
"$BIN" geo search target/example.ogx bakery --focus 139.7015,35.6895

# 2. Routing
"$BIN" match build --input "$INPUT" --release-id synthetic --output target/example.omg
"$BIN" route build-backbone --input "$INPUT" --release-id synthetic --output target/example.org
"$BIN" route run --omg target/example.omg --from 139.7001,35.6895 --to 139.7029,35.6895 \
  --mode car --metric fastest

# 3. Map matching
"$BIN" match run target/example.omg "$LINE" \
  --preset presets/tokyo_expressway.toml --output target/example-match.json
```

Run `shirube --help` or `shirube <subcommand> --help` for full option details.

## Preparing Overture Maps Data

`shirube` reads Overture Maps Schema v2.0.0 records as JSONL or GeoJSON. Extract any bounding box from an Overture Maps release for the types needed by each command:

| Command | Required Overture `theme` / `type` |
| --- | --- |
| `geo build` / `geo build-stream` | `divisions/division`, `divisions/division_area`, `addresses/address`, `places/place` |
| `match build` / `route build-backbone` | `transportation/segment`, `transportation/connector` |

### Option 1: Extract a bounding box to JSONL with DuckDB

Using [DuckDB](https://duckdb.org/) with the `spatial` and `httpfs` extensions, you can clip any bounding box directly from Overture's public S3 GeoParquet bucket and write JSONL (`ST_AsGeoJSON(geometry)::JSON AS geometry`):

```sql
INSTALL spatial; LOAD spatial;
INSTALL httpfs;  LOAD httpfs;
SET s3_region='us-west-2';

-- Replace <RELEASE> with an Overture release ID (e.g. 2026-11-18.0)
-- and adjust the bbox coordinates (west, east, south, north) to your area of interest.

-- Road segments (for match / route)
COPY (
  SELECT * EXCLUDE (geometry), ST_AsGeoJSON(geometry)::JSON AS geometry
  FROM read_parquet('s3://overturemaps-us-west-2/release/<RELEASE>/theme=transportation/type=segment/*', hive_partitioning=1)
  WHERE subtype = 'road'
    AND bbox.xmin <= -122.30 AND bbox.xmax >= -122.40
    AND bbox.ymin <= 47.65   AND bbox.ymax >= 47.55
) TO 'segments.jsonl' (FORMAT JSON);

-- Road connectors (for match / route)
COPY (
  SELECT * EXCLUDE (geometry), ST_AsGeoJSON(geometry)::JSON AS geometry
  FROM read_parquet('s3://overturemaps-us-west-2/release/<RELEASE>/theme=transportation/type=connector/*', hive_partitioning=1)
  WHERE bbox.xmin <= -122.30 AND bbox.xmax >= -122.40
    AND bbox.ymin <= 47.65   AND bbox.ymax >= 47.55
) TO 'connectors.jsonl' (FORMAT JSON);
```

Export `divisions/division`, `divisions/division_area`, `addresses/address`, and `places/place` the same way for `geo`, or concatenate multiple `.jsonl` files into a single `overture.jsonl`.

> Note: If your DuckDB version reads `geometry` as raw WKB `BLOB` instead of `GEOMETRY`, wrap it with `ST_GeomFromWKB(geometry)`.

Then build archives from the extracted files:

```sh
# Small-to-medium extract
shirube match build --input connectors.jsonl --input segments.jsonl --release-id <RELEASE> --output area.omg
shirube geo build --input divisions.jsonl --input division_areas.jsonl --input addresses.jsonl --input places.jsonl \
  --release-id <RELEASE> --output area.ogx

# Large extract (streaming build with bounded memory)
shirube geo build-stream \
  --divisions divisions.jsonl --divisions division_areas.jsonl \
  --data addresses.jsonl --data places.jsonl \
  --release-id <RELEASE> --output region.ogx
```

### Option 2: Download GeoJSON with the `overturemaps` CLI

For small areas, you can also use the official [`overturemaps` Python CLI](https://docs.overturemaps.org/getting-data/overturemaps-py/) and pass the resulting GeoJSON files directly to `--input`:

```sh
overturemaps download --bbox=-122.40,47.55,-122.30,47.65 -f geojson --type=segment   -o segments.geojson
overturemaps download --bbox=-122.40,47.55,-122.30,47.65 -f geojson --type=connector -o connectors.geojson

shirube match build --input connectors.geojson --input segments.geojson --release-id <RELEASE> --output area.omg
```

## Commands

| Command | Description |
| --- | --- |
| `shirube geo build` | Build a `.ogx` geocoding archive from JSON / JSONL / GeoJSON |
| `shirube geo build-stream` | Stream large JSONL inputs into a `.ogx` archive with bounded memory |
| `shirube geo search` | Forward search for addresses and places (`--focus LON,LAT` for proximity bias) |
| `shirube geo autocomplete` | Prefix autocomplete for addresses and places |
| `shirube route build-backbone` | Build a long-distance backbone archive (`.org`) |
| `shirube route run` | Route across a `.omg` file or tile directory (with optional `.org` backbone) |
| `shirube match build` | Build a road topology graph (`.omg`) |
| `shirube match run` | Map-match a GeoJSON `LineString` onto the road graph |
| `shirube match inspect` | Inspect tile counts, GERS IDs, and turn restrictions in an `.omg` file |
| `shirube match bench` | Benchmark and diff two map-matching presets against a reference result |

## License & Data Attribution

- **Source code**: [MIT License](LICENSE)
- **Data attribution**: Overture Maps Foundation data carries theme-specific licenses (`Divisions` and `Transportation`: ODbL 1.0; `Places`: CDLA Permissive 2.0 and source-specific terms; `Addresses`: source-dependent). `geo build`, `geo build-stream`, `match build`, and `route build-backbone` automatically emit a sidecar `.attribution.json` recording the release ID and source licenses. See [Overture Maps Attribution](https://docs.overturemaps.org/attribution/).
