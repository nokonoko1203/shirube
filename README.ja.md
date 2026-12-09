# shirube

[English](README.md) | [日本語](README.ja.md)

[Overture Maps](https://overturemaps.org/) のデータから、DB サーバーなしで住所・施設検索、ルート検索、道路マップマッチングを行う Rust 製 CLI です。

**デモサイト（日本データでの動作例）：** https://shirube.nokonoko1203.com/

## 主な機能

- **住所・施設検索（`shirube geo`）**：Overture Maps の `divisions`・`addresses`・`places` を単一の不変アーカイブ（`.ogx`）へ構築し、順引き検索・入力補完・近傍カテゴリ検索を行います。大規模データ向けのストリーミング構築（`build-stream`）にも対応しています。
- **ルート検索（`shirube route`）**：道路グラフタイル（`.omg`）と幹線アーカイブ（`.org`）を使い、通行規制や右左折禁止を考慮して車・自転車・徒歩の時間優先または距離優先の経路を求めます。
- **マップマッチング（`shirube match`）**：道路トポロジグラフ（`.omg`）を構築し、入力 `LineString`（GeoJSON）を Overture 道路網へマッチングして形状と方向付き GERS 区間列を返します。

## インストール

macOS（Apple Silicon / Intel）・Linux（`x86_64` / `aarch64`）・Windows（`x86_64`）向けのビルド済みバイナリを [GitHub Releases](https://github.com/nokonoko1203/shirube/releases) で配布しています。

**macOS / Linux：**

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/nokonoko1203/shirube/releases/latest/download/shirube-installer.sh | sh
```

**Windows（PowerShell）：**

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/nokonoko1203/shirube/releases/latest/download/shirube-installer.ps1 | iex"
```

**Cargo でインストール（Rust Edition 2024 が必要）：**

```sh
cargo install --git https://github.com/nokonoko1203/shirube shirube
```

<details>
<summary>ソースからビルドする</summary>

```sh
cargo test --workspace
cargo build --release -p shirube
```

ビルドしたバイナリは `target/release/shirube` に出力されます。

</details>

## クイックスタート（同梱の合成データ）

同梱の合成データ（`bins/shirube/tests/fixtures/overture.jsonl`、`line.geojson`）を使い、外部データをダウンロードせずに全機能を試せます。入力は Overture Schema v2.0.0 準拠の JSON / JSONL / GeoJSON `FeatureCollection`（WGS84 経度・緯度順）に対応しています。

```sh
BIN=target/release/shirube
INPUT=bins/shirube/tests/fixtures/overture.jsonl
LINE=bins/shirube/tests/fixtures/line.geojson

# 1. 住所・施設検索
"$BIN" geo build --input "$INPUT" --release-id synthetic --output target/example.ogx
"$BIN" geo autocomplete target/example.ogx セン
"$BIN" geo search target/example.ogx bakery --focus 139.7015,35.6895

# 2. ルート検索
"$BIN" match build --input "$INPUT" --release-id synthetic --output target/example.omg
"$BIN" route build-backbone --input "$INPUT" --release-id synthetic --output target/example.org
"$BIN" route run --omg target/example.omg --from 139.7001,35.6895 --to 139.7029,35.6895 \
  --mode car --metric fastest

# 3. マップマッチング
"$BIN" match run target/example.omg "$LINE" \
  --preset presets/tokyo_expressway.toml --output target/example-match.json
```

各サブコマンドのオプション一覧は `shirube --help`、`shirube <subcommand> --help` で確認できます。

## Overture Maps データの切り出しと準備

`shirube` は Overture Maps Schema v2.0.0 準拠の JSONL または GeoJSON を入力に取ります。任意の地域（バウンディングボックス）から、使いたい機能に対応する `theme` / `type` を切り出してください。

| コマンド | 必要な Overture `theme` / `type` |
| --- | --- |
| `geo build` / `geo build-stream` | `divisions/division`, `divisions/division_area`, `addresses/address`, `places/place` |
| `match build` / `route build-backbone` | `transportation/segment`, `transportation/connector` |

### 方法 1：DuckDB で S3 の GeoParquet から bbox を切り出して JSONL を作る

[DuckDB](https://duckdb.org/) の `spatial`・`httpfs` 拡張を使うと、Overture Maps 公開 S3 バケットから任意の bbox を直接切り出し、`geometry` を GeoJSON 形式の JSONL として出力できます。

```sql
INSTALL spatial; LOAD spatial;
INSTALL httpfs;  LOAD httpfs;
SET s3_region='us-west-2';

-- <RELEASE> には Overture のリリース ID（例: 2026-11-18.0）を指定し、
-- bbox（西・東・南・北）を対象エリアに合わせて変更してください。

-- 道路セグメント（match / route 用）
COPY (
  SELECT * EXCLUDE (geometry), ST_AsGeoJSON(geometry)::JSON AS geometry
  FROM read_parquet('s3://overturemaps-us-west-2/release/<RELEASE>/theme=transportation/type=segment/*', hive_partitioning=1)
  WHERE subtype = 'road'
    AND bbox.xmin <= -122.30 AND bbox.xmax >= -122.40
    AND bbox.ymin <= 47.65   AND bbox.ymax >= 47.55
) TO 'segments.jsonl' (FORMAT JSON);

-- 道路コネクタ（match / route 用）
COPY (
  SELECT * EXCLUDE (geometry), ST_AsGeoJSON(geometry)::JSON AS geometry
  FROM read_parquet('s3://overturemaps-us-west-2/release/<RELEASE>/theme=transportation/type=connector/*', hive_partitioning=1)
  WHERE bbox.xmin <= -122.30 AND bbox.xmax >= -122.40
    AND bbox.ymin <= 47.65   AND bbox.ymax >= 47.55
) TO 'connectors.jsonl' (FORMAT JSON);
```

`geo` 用に `divisions/division`・`divisions/division_area`・`addresses/address`・`places/place` も同様に切り出せます。複数ファイルの JSONL を 1 つの `overture.jsonl` に結合しても構いません。

> 注：お使いの DuckDB のバージョンで `geometry` 列が WKB の `BLOB` として読み込まれる場合は、`ST_GeomFromWKB(geometry)` で囲んでください。

切り出した JSONL からアーカイブを構築します。

```sh
# 小〜中規模エリア
shirube match build --input connectors.jsonl --input segments.jsonl --release-id <RELEASE> --output area.omg
shirube geo build --input divisions.jsonl --input division_areas.jsonl --input addresses.jsonl --input places.jsonl \
  --release-id <RELEASE> --output area.ogx

# 大規模エリア（省メモリなストリーミング構築）
shirube geo build-stream \
  --divisions divisions.jsonl --divisions division_areas.jsonl \
  --data addresses.jsonl --data places.jsonl \
  --release-id <RELEASE> --output region.ogx
```

### 方法 2：`overturemaps` CLI で GeoJSON をダウンロードする

狭い範囲であれば、公式の [`overturemaps` Python CLI](https://docs.overturemaps.org/getting-data/overturemaps-py/) で GeoJSON をダウンロードし、そのまま `--input` に渡すこともできます。

```sh
overturemaps download --bbox=-122.40,47.55,-122.30,47.65 -f geojson --type=segment   -o segments.geojson
overturemaps download --bbox=-122.40,47.55,-122.30,47.65 -f geojson --type=connector -o connectors.geojson

shirube match build --input connectors.geojson --input segments.geojson --release-id <RELEASE> --output area.omg
```

## コマンド一覧

| コマンド | 用途 |
| --- | --- |
| `shirube geo build` | JSON / JSONL / GeoJSON から `.ogx` アーカイブを構築 |
| `shirube geo build-stream` | 大規模 JSONL からストリーミングで `.ogx` を構築 |
| `shirube geo search` | 住所・施設の順引き検索（`--focus LON,LAT` で近傍優先） |
| `shirube geo autocomplete` | 住所・施設名の入力補完 |
| `shirube route build-backbone` | 長距離用の幹線アーカイブ（`.org`）を構築 |
| `shirube route run` | `.omg`（ファイルまたはタイルディレクトリ）と `.org` で経路探索 |
| `shirube match build` | 道路グラフ（`.omg`）を構築 |
| `shirube match run` | GeoJSON `LineString` を道路網へマップマッチング |
| `shirube match inspect` | `.omg` タイルの件数・GERS ID・右左折規制を検査 |
| `shirube match bench` | プリセット間のマッチング精度を比較 |

## ライセンスとデータ帰属

- **ソースコード**：[MIT License](LICENSE)
- **データ帰属**：Overture Maps Foundation のデータはテーマごとにライセンスが異なります（`Divisions`・`Transportation` は ODbL 1.0、`Places` は CDLA Permissive 2.0 や原典別ライセンス、`Addresses` は原典依存）。`geo build`・`geo build-stream`・`match build`・`route build-backbone` は出力先と同名の `.attribution.json` に参照リリースと原典ライセンスを記録します。詳細は [Overture Maps Attribution](https://docs.overturemaps.org/attribution/) を参照してください。
