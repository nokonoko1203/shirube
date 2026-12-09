# shirube

Overture Maps の日本データから、DB サーバーなしで住所・施設検索、ルート検索、道路マップマッチングを行う Rust 製 CLI です。

## 主な機能

- **住所・施設検索（`shirube geo`）**：Overture Maps の `divisions`・`addresses`・`places` を単一アーカイブ（`.ogx`）へ構築し、順引き検索・入力補完・近傍カテゴリ検索を行います。大規模データ向けのストリーミング構築（`build-stream`）にも対応しています。
- **ルート検索（`shirube route`）**：道路グラフタイル（`.omg`）と全国幹線アーカイブ（`.org`）を使い、時間優先または距離優先で経路を求めます。
- **マップマッチング（`shirube match`）**：道路グラフ（`.omg`）を構築し、入力 `LineString`（GeoJSON）を Overture 道路網へマッチングして形状と方向付き GERS 区間列を返します。

## ビルド

Rust ツールチェーン（Edition 2024 対応）が必要です。

```sh
cargo test --workspace
cargo build --release -p shirube
```

ビルドしたバイナリは `target/release/shirube` に出力されます。

## クイックスタート

同梱の合成データ（`bins/shirube/tests/fixtures/overture.jsonl`、`line.geojson`）で各機能を試せます。入力は Overture Schema v2.0.0 準拠の JSON / JSONL / GeoJSON FeatureCollection（WGS84 経度・緯度順）に対応しています。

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

## コマンド一覧

| コマンド | 用途 |
| --- | --- |
| `shirube geo build` | JSON / JSONL から `.ogx` アーカイブを構築 |
| `shirube geo build-stream` | 大規模 JSONL からストリーミングで `.ogx` を構築 |
| `shirube geo search` | 住所・施設の順引き検索（`--focus` で近傍優先） |
| `shirube geo autocomplete` | 住所・施設名の入力補完 |
| `shirube route build-backbone` | 全国幹線アーカイブ（`.org`）を構築 |
| `shirube route run` | `.omg`（ファイルまたはタイルディレクトリ）と `.org` で経路探索 |
| `shirube match build` | 道路グラフ（`.omg`）を構築 |
| `shirube match run` | GeoJSON `LineString` を道路網へマップマッチング |
| `shirube match inspect` | `.omg` タイルの件数・GERS ID・右左折規制を検査 |
| `shirube match bench` | プリセット間のマッチング精度を比較 |

## ライセンスとデータ帰属

- **ソースコード**：[MIT License](LICENSE)
- **データ帰属**：Overture Maps Foundation のデータはテーマごとにライセンスが異なります（`Divisions`・`Transportation` は ODbL 1.0、`Places` は CDLA Permissive 2.0 や原典別ライセンス、`Addresses` は原典依存）。`geo build`・`match build`・`route build-backbone` は出力先と同名の `.attribution.json` に参照リリースと原典ライセンスを記録します。詳細は [Overture Maps Attribution](https://docs.overturemaps.org/attribution/) を参照してください。
