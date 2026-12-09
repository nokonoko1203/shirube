//! Build and open a native single-file OGX geocoder archive.

mod archive;
mod index;
mod records;
mod stream;

use geo_core::{GeoIndex, IoUsage, SearchResult};
use overture_schema::{Attribution, Feature};
use std::{io, path::Path};

pub use archive::FileStore;
pub use stream::build_streaming;
pub type Error = io::Error;

pub use geo_core::{AreaSelection, Manifest, Profile, Section, SectionKind};

#[derive(Clone, Debug, Default)]
pub struct BuildOptions {
    pub profile: Profile,
    pub perspective_country: Option<String>,
    pub country_filter: Option<String>,
}

pub fn build(
    path: impl AsRef<Path>,
    features: &[Feature],
    release_id: &str,
    profile: Profile,
) -> Result<Attribution, Error> {
    build_with_options(
        path,
        features,
        release_id,
        BuildOptions {
            profile,
            ..Default::default()
        },
    )
}

pub fn build_with_options(
    path: impl AsRef<Path>,
    features: &[Feature],
    release_id: &str,
    options: BuildOptions,
) -> Result<Attribution, Error> {
    let divisions: Vec<_> = features
        .iter()
        .filter(|feature| matches!(feature, Feature::Division(_) | Feature::DivisionArea(_)))
        .collect();
    stream::build_archive(path.as_ref(), &divisions, release_id, options, |ingest| {
        for feature in features
            .iter()
            .filter(|f| matches!(f, Feature::Address(_) | Feature::Place(_)))
        {
            ingest(feature)?;
        }
        Ok(())
    })
}

#[cfg(test)]
fn build_v2_fixture(
    path: impl AsRef<Path>,
    features: &[Feature],
    release_id: &str,
    options: BuildOptions,
) -> Result<Attribution, Error> {
    use geo_core::SHORT_BLOCK_LIMIT;
    if release_id.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "OGX release ID is empty",
        ));
    }
    let searchable: Vec<_> = features
        .iter()
        .filter(|feature| {
            matches!(
                feature,
                Feature::Division(_)
                    | Feature::DivisionArea(_)
                    | Feature::Place(_)
                    | Feature::Address(_)
            )
        })
        .collect();
    let attribution = Attribution::collect(release_id, searchable.iter().copied());
    let groups = match options.profile {
        Profile::Unified => vec![(SectionKind::Unified, searchable)],
        Profile::Isolated => {
            let (odbl, remaining) = searchable.into_iter().partition(|feature| is_odbl(feature));
            vec![(SectionKind::NonOdbl, remaining), (SectionKind::Odbl, odbl)]
        }
    };

    archive::write(path.as_ref(), |writer| {
        let mut manifest = Manifest {
            format_version: 2,
            country_filter: None,
            normalizer_version: None,
            taxonomy_version: None,
            profile: options.profile,
            release_id: release_id.to_owned(),
            perspective_country: options.perspective_country.clone(),
            sections: Vec::new(),
        };
        for (kind, group) in groups {
            let section_attribution = Attribution::collect(release_id, group.iter().copied());
            let data =
                records::prepare(&group, release_id, options.perspective_country.as_deref())?;
            let start = writer.offset;
            let short_limit = match options.profile {
                Profile::Unified => SHORT_BLOCK_LIMIT,
                Profile::Isolated => SHORT_BLOCK_LIMIT / 2,
            };
            let index = index::write_index(writer, data.entries, data.dictionary, short_limit)?;
            manifest.sections.push(Section {
                kind,
                attribution: section_attribution,
                index,
                offsets: [start, writer.offset],
                selected_areas: data.area_selections,
            });
        }
        Ok(manifest)
    })?;
    Ok(attribution)
}

fn is_odbl(feature: &Feature) -> bool {
    let sources = &feature.common().sources;
    matches!(feature, Feature::Division(_) | Feature::DivisionArea(_))
        || sources.iter().any(|source| {
            source.license.as_ref().is_some_and(|license| {
                let folded = license.to_ascii_lowercase();
                folded.contains("odbl")
                    || folded.contains("opendatacommons.org/licenses/odbl")
                    || folded.contains("open database license")
            })
        })
        || (matches!(feature, Feature::Address(_))
            && (sources.is_empty() || sources.iter().any(|source| source.license.is_none())))
}

pub struct Ogx {
    pub manifest: Manifest,
    /// Physical reads incurred once when opening the archive.
    pub open_io: IoUsage,
    index: GeoIndex<FileStore>,
}

impl Ogx {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let (store, manifest, open_io) = archive::open(path.as_ref())?;
        let index = GeoIndex::new(
            store,
            manifest
                .sections
                .iter()
                .map(|section| section.index.clone())
                .collect(),
        )
        .with_normalizer_version(manifest.normalizer_version)
        .with_ranges(manifest.ranges());
        Ok(Self {
            manifest,
            open_io,
            index,
        })
    }

    pub fn search(&self, query: &str) -> Result<SearchResult, Error> {
        self.search_with_focus(query, None)
    }

    pub fn search_with_focus(
        &self,
        query: &str,
        focus: Option<[f64; 2]>,
    ) -> Result<SearchResult, Error> {
        self.index.search(query, focus)
    }

    pub fn autocomplete(&self, query: &str) -> Result<SearchResult, Error> {
        self.index.autocomplete(query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        fs::{self, File},
        io::{Read, Seek, SeekFrom},
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static ID: AtomicU64 = AtomicU64::new(0);
    pub(super) struct TempArchive(pub(super) PathBuf);

    impl TempArchive {
        pub(super) fn new() -> Self {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
            fs::create_dir_all(&dir).unwrap();
            Self(dir.join(format!(
                "geo-{}-{}.ogx",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            )))
        }
    }

    impl Drop for TempArchive {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn build_legacy(
        path: &Path,
        features: &[Feature],
        release: &str,
        profile: Profile,
    ) -> Result<Attribution, Error> {
        build_v2_fixture(
            path,
            features,
            release,
            BuildOptions {
                profile,
                ..Default::default()
            },
        )
    }

    fn fixture() -> Vec<Feature> {
        overture_schema::parse_fixtures(&json!([
            {"id":"tokyo","type":"division","country":"JP","subtype":"region","names":{"primary":"東京都"},
             "geometry":{"type":"Point","coordinates":[139.7,35.7]}},
            {"id":"chiyoda","type":"division","country":"JP","subtype":"locality","names":{"primary":"千代田区"},
             "parent_division_id":"tokyo","geometry":{"type":"Point","coordinates":[139.7,35.7]}},
            {"id":"town","type":"division","country":"JP","subtype":"neighborhood","names":{"primary":"一番町"},
             "parent_division_id":"chiyoda","geometry":{"type":"Point","coordinates":[139.7,35.7]}},
            {"id":"town-area","type":"division_area","country":"JP","subtype":"neighborhood",
             "division_id":"town","is_land":true,
             "geometry":{"type":"Polygon","coordinates":[[[139,35],[140,35],[140,36],[139,36],[139,35]]]}},
            {"id":"town-alt","type":"division_area","country":"JP","subtype":"neighborhood",
             "division_id":"town","is_territorial":true,"perspectives":{"accepted_by":["JP"]},
             "geometry":{"type":"Polygon","coordinates":[[[138,34],[141,34],[141,37],[138,37],[138,34]]]}},
            {"id":"addr","type":"address","country":"JP","street":"一番町","number":"2","postal_city":"原文の郵便市",
             "address_levels":[{"value":"東京都"},{"value":"千代田区"}],"sources":[{"dataset":"open","license":"CC0-1.0"}],
             "geometry":{"type":"Point","coordinates":[139.7,35.7]}},
            {"id":"place","type":"place","names":{"primary":"ｾﾝﾀｰ北ホテル１１"},"operating_status":null,
             "confidence":null,"taxonomy":{"primary":"hotel","hierarchy":["lodging"],"alternates":["conference_center"]},
             "geometry":{"type":"Point","coordinates":[139.71,35.71]}},
            {"id":"closed","type":"place","names":{"primary":"センター北ホテル１２"},"operating_status":"permanently_closed",
             "geometry":{"type":"Point","coordinates":[139.71,35.71]}}
        ]).to_string()).unwrap()
    }

    #[test]
    fn native_archive_roundtrips_japanese_forward_and_both_prefix_lengths() {
        let path = TempArchive::new();
        let fixture = fixture();
        let attribution = build_legacy(&path.0, &fixture, "synthetic", Profile::Unified).unwrap();
        assert!(attribution.theme_licenses.contains_key("divisions"));
        let archive = Ogx::open(&path.0).unwrap();
        assert_eq!(archive.manifest.release_id, "synthetic");
        assert_eq!(archive.open_io.physical_reads, 2);
        assert_eq!(
            archive.manifest.sections[0].selected_areas[0].selected_area_id,
            "town-area"
        );
        let found = archive.search("一番町二丁目").unwrap();
        let address = found
            .hits
            .iter()
            .find(|hit| hit.summary.id == "addr")
            .unwrap();
        let address = address.document.as_ref().unwrap();
        assert_eq!(address.admin_hierarchy, ["東京都", "千代田区", "一番町"]);
        assert_eq!(
            address.raw_address.as_ref().unwrap()["postal_city"],
            "原文の郵便市"
        );
        assert_eq!(address.source_release, "synthetic");
        assert!(!found.meta.truncated);

        let short = archive.autocomplete("ｾﾝ").unwrap();
        assert_eq!(short.hits.len(), 1);
        assert_eq!(short.hits[0].summary.id, "place");
        assert_eq!(short.meta.io.physical_reads, 2);
        assert_eq!(short.meta.io.document_reads, 0);
        assert!(short.meta.io.transferred_bytes <= 256 * 1024);

        let long = archive.autocomplete("センター北").unwrap();
        assert_eq!(long.hits.len(), 1);
        assert_eq!(long.hits[0].summary.id, "place");
        assert_eq!(long.meta.io.document_reads, 1);

        let poi = archive.search("センター北ホテル11").unwrap();
        assert_eq!(poi.hits[0].summary.id, "place");
        assert_eq!(poi.hits[0].document.as_ref().unwrap().confidence, None);
        let alternate = archive.search("conference center").unwrap();
        assert_eq!(alternate.hits[0].summary.id, "place");
    }

    #[test]
    fn isolated_non_odbl_blocks_are_independent_of_divisions() {
        let complete = TempArchive::new();
        let without_divisions = TempArchive::new();
        let mut fixture = fixture();
        build_v2_fixture(
            &complete.0,
            &fixture,
            "synthetic",
            BuildOptions {
                profile: Profile::Isolated,
                perspective_country: Some("JP".into()),
                ..Default::default()
            },
        )
        .unwrap();
        fixture.retain(|feature| feature.theme() != "divisions");
        build_legacy(
            &without_divisions.0,
            &fixture,
            "synthetic",
            Profile::Isolated,
        )
        .unwrap();
        let archive = Ogx::open(&complete.0).unwrap();
        let baseline = Ogx::open(&without_divisions.0).unwrap();
        let data = &archive.manifest.sections[0];
        assert_eq!(data.kind, SectionKind::NonOdbl);
        assert!(!data.attribution.theme_licenses.contains_key("divisions"));
        assert!(data.selected_areas.is_empty());
        assert_eq!(data.offsets, baseline.manifest.sections[0].offsets);
        let bytes = |path: &Path| {
            let [start, end] = data.offsets;
            let mut file = File::open(path).unwrap();
            file.seek(SeekFrom::Start(start)).unwrap();
            let mut slice = vec![0_u8; (end - start) as usize];
            file.read_exact(&mut slice).unwrap();
            slice
        };
        assert_eq!(bytes(&complete.0), bytes(&without_divisions.0));
        let inline = archive.autocomplete("一").unwrap();
        assert!(inline.meta.io.physical_reads <= 4);
        assert!(inline.meta.io.transferred_bytes <= 256 * 1024);
        assert_eq!(inline.meta.io.document_reads, 0);
        let compared = archive.search("千代田区").unwrap();
        let baseline_score = baseline.search("千代田区").unwrap().hits[0].score;
        let score = compared
            .hits
            .iter()
            .find(|hit| hit.summary.id == "addr")
            .unwrap()
            .score;
        assert_eq!(score, baseline_score + 6.0);
        assert_eq!(
            archive.manifest.sections[1].selected_areas[0].selected_area_id,
            "town-alt"
        );
        let found = archive.search("一番町").unwrap();
        assert!(found.hits.iter().any(|hit| hit.summary.id == "town"));
        let address = found
            .hits
            .iter()
            .find(|hit| hit.summary.id == "addr")
            .unwrap();
        assert!(
            address
                .document
                .as_ref()
                .unwrap()
                .admin_hierarchy
                .is_empty()
        );
    }

    #[test]
    fn rarest_term_keeps_exact_results_within_budget_while_broad_query_truncates() {
        let path = TempArchive::new();
        let mut rows: Vec<_> = (0..690).map(|index| json!({
            "id": format!("common-{index:04}"), "type": "place", "names": {"primary": "共通"},
            "geometry": {"type":"Point", "coordinates":[139,35]}
        })).collect();
        rows.push(
            json!({"id":"rare","type":"place","names":{"primary":"共通 稀少"},
             "geometry":{"type":"Point","coordinates":[139,35]}}),
        );
        let records = overture_schema::parse_fixtures(&json!(rows).to_string()).unwrap();
        build_legacy(&path.0, &records, "synthetic", Profile::Unified).unwrap();
        let archive = Ogx::open(&path.0).unwrap();
        let exact = archive.search("共通 稀少").unwrap();
        assert_eq!(exact.hits.len(), 1);
        assert_eq!(exact.hits[0].summary.id, "rare");
        assert!(!exact.meta.truncated);
        let broad = archive.search("共通").unwrap();
        assert_eq!(broad.hits.len(), 10);
        assert!(broad.meta.truncated);
        assert_eq!(broad.meta.io.physical_reads, 20);
        assert_eq!(broad.meta.io.document_reads, 10);
        let inline = archive.autocomplete("共").unwrap();
        assert_eq!(inline.hits.len(), 15);
        assert_eq!(inline.meta.io.physical_reads, 2);
    }

    #[test]
    fn splits_thirty_thousand_places_into_bounded_search_and_inline_chunks() {
        use geo_core::{BlockKind, ChunkDirectory, Directory, IoBudget, SHORT_BLOCK_LIMIT};

        let path = TempArchive::new();
        let rows: Vec<_> = (0..30_000)
            .map(|index| {
                let kanji = char::from_u32(0x4e00 + index % 2048).unwrap();
                json!({
                    "id": format!("place-{index:05}"),
                    "type": "place",
                    "names": {
                        "primary": format!("集中試験{index:05}"),
                        "common": {
                            "en": format!("englishprefix{index:05}"),
                            "ja": format!("{kanji}駅")
                        }
                    },
                    "geometry": {"type":"Point", "coordinates":[139,35]}
                })
            })
            .collect();
        let records = overture_schema::parse_fixtures(&json!(rows).to_string()).unwrap();
        build_legacy(&path.0, &records, "synthetic", Profile::Isolated).unwrap();

        let (store, manifest, _) = archive::open(&path.0).unwrap();
        let refs = &manifest.sections[0].index;
        let mut budget = IoBudget::new(2, 1024 * 1024, 4 * 1024 * 1024, 1);
        let directory: Directory = budget
            .read(&store, refs.search, BlockKind::Directory, 1)
            .unwrap()
            .unwrap();
        let inline: ChunkDirectory = budget
            .read(&store, refs.inline, BlockKind::Directory, 1)
            .unwrap()
            .unwrap();
        for chunks in [directory.chunks, inline] {
            assert!(chunks.0.len() > 10);
            for (_, block) in chunks.0 {
                assert!(block.compressed as usize <= SHORT_BLOCK_LIMIT / 2);
                assert!(block.expanded as usize <= SHORT_BLOCK_LIMIT / 2);
            }
        }

        let archive = Ogx::open(&path.0).unwrap();
        for index in [0, 15_000, 29_999] {
            let id = format!("place-{index:05}");
            for term in [
                format!("集中試験{index:05}"),
                format!("englishprefix{index:05}"),
            ] {
                let result = archive.search(&term).unwrap();
                assert_eq!(result.hits.len(), 1);
                assert_eq!(result.hits[0].summary.id, id);
                let result = archive.autocomplete(&term).unwrap();
                assert_eq!(result.hits.len(), 1);
                assert_eq!(result.hits[0].summary.id, id);
            }
        }
        let short = archive.autocomplete("丠駅").unwrap();
        assert_eq!(short.hits.len(), 15);
        assert_eq!(short.meta.io.document_reads, 0);
        assert!(short.hits.iter().any(|hit| hit.summary.id == "place-00032"));

        for prefix in ["集中試験", "englishprefix"] {
            let broad = archive.autocomplete(prefix).unwrap();
            assert!(broad.meta.truncated);
            assert!(!broad.hits.is_empty());
            assert!(broad.meta.io.physical_reads <= 20);
        }
    }

    #[test]
    fn archive_rejects_out_of_bounds_offsets() {
        let path = TempArchive::new();
        build_legacy(&path.0, &fixture(), "synthetic", Profile::Unified).unwrap();
        let mut bytes = fs::read(&path.0).unwrap();
        bytes[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        fs::write(&path.0, bytes).unwrap();
        let error = Ogx::open(&path.0).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    fn v3_features() -> Vec<Feature> {
        overture_schema::parse_fixtures(&json!([
            {"id":"jp","type":"division","country":"JP","subtype":"country","names":{"primary":"日本"},"geometry":{"type":"Point","coordinates":[139.2,35.1]}},
            {"id":"jp-land","type":"division_area","country":"JP","subtype":"country","class":"land","division_id":"jp","geometry":{"type":"Polygon","coordinates":[[[139,34],[142,34],[142,45],[139,45],[139,34]]]}},
            {"id":"tokyo","type":"division","country":"JP","subtype":"region","names":{"primary":"東京都"},"geometry":{"type":"Point","coordinates":[139.5,35.5]}},
            {"id":"tokyo-land","type":"division_area","country":"JP","subtype":"region","is_land":true,"division_id":"tokyo",
             "geometry":{"type":"MultiPolygon","coordinates":[[[[139,35],[140,35],[140,36],[139,36],[139,35]],[[139.4,35.4],[139.6,35.4],[139.6,35.6],[139.4,35.6],[139.4,35.4]]],[[[140,35],[140.1,35],[140.1,35.1],[140,35.1],[140,35]]]]}},
            {"id":"sapporo","type":"division","country":"JP","subtype":"locality","geometry":{"type":"Point","coordinates":[141.3,43.1]},
             "names":{"primary":"札幌市","common":{"en":"Sapporo","ja-Hira":"さっぽろし"},"rules":[
               {"value":"Sapporo City","language":"en","variant":"official","perspectives":{"accepted_by":["JP"]}},
               {"value":"Never Include","language":"en","variant":"official","perspectives":{"accepted_by":["KR"]}}]}},
            {"id":"campus","type":"place","names":{"primary":"西新宿東京都庁第一本庁舎"},"addresses":[{"country":"JP"}],
             "taxonomy":{"primary":"government_office","hierarchy":["community_and_government","government_office"]},
             "geometry":{"type":"Point","coordinates":[139.69,35.69]}},
            {"id":"station","type":"place","names":{"primary":"JR 山手線渋谷駅"},"addresses":[{"country":"JP"}],"basic_category":"train_station",
             "geometry":{"type":"Point","coordinates":[139.70,35.65]}},
            {"id":"other-station","type":"place","names":{"primary":"渋谷駅"},"addresses":[{"country":"JP"}],"basic_category":"lodging",
             "geometry":{"type":"Point","coordinates":[135.5,34.7]}},
            {"id":"foreign","type":"place","names":{"primary":"外国だけの病院"},"addresses":[{},{"country":"KR"}],"basic_category":"hospital",
             "sources":[{"dataset":"foreign-only"}],"geometry":{"type":"Point","coordinates":[139.7,35.65]}},
            {"id":"domestic","type":"place","names":{"primary":"国内病院"},"addresses":[{},{"country":"JP"}],"basic_category":"hospital",
             "taxonomy":{"primary":"hospital","hierarchy":["health_care","hospital"],"alternates":["hospital"]},
             "geometry":{"type":"Point","coordinates":[139.7,35.65]}},
            {"id":"conflict","type":"place","names":{"primary":"国内競合施設"},"addresses":[{"country":"KR"},{"country":"JP"}],
             "geometry":{"type":"Point","coordinates":[139.8,35.65]}},
            {"id":"no-country","type":"place","names":{"primary":"国内国コードなし"},"geometry":{"type":"Point","coordinates":[139.6,35.65]}},
            {"id":"offshore","type":"place","names":{"primary":"海上日本施設"},"addresses":[{"country":"JP"}],
             "geometry":{"type":"Point","coordinates":[138.9,35.65]}},
            {"id":"known-foreign","type":"place","names":{"primary":"国外競合施設"},"addresses":[{"country":"KR"},{"country":"JP"}],
             "geometry":{"type":"Point","coordinates":[128.9,35.65]}},
            {"id":"address","type":"address","country":"JP","street":"大字本町一丁目","number":"265",
             "address_levels":[{"value":"埼玉県"},{"value":"北足立郡伊奈町"}],
             "geometry":{"type":"Point","coordinates":[139.62,35.99]}},
            {"id":"address2","type":"address","country":"JP","street":"大字本町一丁目","number":"266",
             "address_levels":[{"value":"埼玉県"},{"value":"北足立郡伊奈町"}],
             "geometry":{"type":"Point","coordinates":[139.63,35.99]}}
        ]).to_string()).unwrap()
    }

    fn assert_budget(result: &SearchResult) {
        let io = result.meta.io;
        assert!(
            io.physical_reads <= 20
                && io.document_reads <= 10
                && io.stages <= geo_core::V3_SEARCH_STAGES
                && io.transferred_bytes <= 4 * 1024 * 1024
                && io.expanded_bytes <= 12 * 1024 * 1024,
            "{io:?}"
        );
    }

    #[test]
    fn v3_division_parent_requires_an_absent_address_street() {
        let path = TempArchive::new();
        let features = overture_schema::parse_fixtures(&json!([
            {"id":"iwate","type":"division","subtype":"region","country":"JP","names":{"primary":"岩手県"},
             "geometry":{"type":"Point","coordinates":[141.15,39.70]}},
            {"id":"fudai","type":"division","subtype":"locality","country":"JP","names":{"primary":"普代村"},
             "parent_division_id":"iwate","geometry":{"type":"Point","coordinates":[141.88,40.00]}},
            {"id":"kurosaki","type":"division","subtype":"neighborhood","country":"JP","names":{"primary":"黒崎"},
             "parent_division_id":"fudai","geometry":{"type":"Point","coordinates":[141.90,39.98]}},
            {"id":"tokyo","type":"division","subtype":"region","country":"JP","names":{"primary":"東京都"},
             "geometry":{"type":"Point","coordinates":[139.70,35.70]}},
            {"id":"shibuya","type":"division","subtype":"locality","country":"JP","names":{"primary":"渋谷区"},
             "parent_division_id":"tokyo","geometry":{"type":"Point","coordinates":[139.70,35.66]}},
            {"id":"shibuya-chome","type":"division","subtype":"neighborhood","country":"JP","names":{"primary":"渋谷一丁目"},
             "parent_division_id":"shibuya","geometry":{"type":"Point","coordinates":[139.70,35.66]}},
            {"id":"shibuya-block","type":"address","country":"JP","street":"渋谷一丁目","number":"2",
             "address_levels":[{"value":"東京都"},{"value":"渋谷区"}],
             "geometry":{"type":"Point","coordinates":[139.70,35.66]}}
        ]).to_string()).unwrap();
        build_with_options(&path.0, &features, "v3-test", BuildOptions::default()).unwrap();
        let archive = Ogx::open(&path.0).unwrap();
        for (query, id, level, tail) in [
            (
                "岩手県普代村  第9地割字銅屋13-2",
                "fudai",
                geo_core::MatchLevel::Municipality,
                "第9地割字銅屋13-2",
            ),
            (
                "普代村黒崎13番地",
                "kurosaki",
                geo_core::MatchLevel::Town,
                "13番地",
            ),
            (
                "普代村黒崎無番地",
                "kurosaki",
                geo_core::MatchLevel::Town,
                "無番地",
            ),
        ] {
            let result = archive.search(query).unwrap();
            assert_budget(&result);
            assert_eq!(result.hits.len(), 1, "{query}");
            assert_eq!(result.hits[0].summary.id, id);
            let matched = result.hits[0].match_info.as_ref().unwrap();
            assert_eq!(matched.level, level);
            assert_eq!(matched.relation, geo_core::MatchRelation::Parent);
            assert_eq!(matched.unmatched_tail, tail);
            assert_eq!(matched.point_source, geo_core::PointSource::DivisionPoint);
        }
        let wrong_prefecture = archive.search("東京都普代村黒崎13番地").unwrap();
        assert_budget(&wrong_prefecture);
        assert!(wrong_prefecture.hits.is_empty());
        let known = archive.search("東京都渋谷区渋谷一丁目2").unwrap();
        assert_budget(&known);
        assert_eq!(known.hits[0].summary.id, "shibuya-block");
        let missing = archive.search("東京都渋谷区渋谷一丁目99999").unwrap();
        assert_budget(&missing);
        assert!(missing.hits.is_empty());
        assert!(!missing.meta.truncated);
    }

    #[test]
    fn v3_builders_share_country_alias_address_and_surface_contracts() {
        let normal = TempArchive::new();
        let streaming = TempArchive::new();
        let divisions = TempArchive::new();
        let data = TempArchive::new();
        let fixture = v3_features();
        let lines = |division: bool| {
            fixture
                .iter()
                .rev()
                .filter(|feature| (feature.theme() == "divisions") == division)
                .map(|feature| serde_json::to_string(feature).unwrap())
                .collect::<Vec<_>>()
                .join(
                    "
",
                )
        };
        fs::write(&divisions.0, lines(true)).unwrap();
        fs::write(&data.0, lines(false)).unwrap();
        let options = BuildOptions {
            profile: Profile::Unified,
            country_filter: Some("jp".into()),
            perspective_country: Some("JP".into()),
        };
        let normal_attr =
            build_with_options(&normal.0, &fixture, "v3-test", options.clone()).unwrap();
        let stream_attr = build_streaming(
            &streaming.0,
            &[&divisions.0],
            &[&data.0],
            "v3-test",
            options,
        )
        .unwrap();
        assert_eq!(normal_attr, stream_attr);
        assert!(
            normal_attr
                .sources
                .iter()
                .all(|source| source.dataset != "foreign-only")
        );
        assert_eq!(
            fs::read(&normal.0).unwrap(),
            fs::read(&streaming.0).unwrap()
        );
        let archive = Ogx::open(&normal.0).unwrap();
        assert_eq!(archive.manifest.format_version, 3);
        assert_eq!(archive.manifest.country_filter.as_deref(), Some("JP"));
        let read = |query: &str| {
            let result = archive.search(query).unwrap();
            assert_budget(&result);
            result.hits
        };
        for query in ["外国だけの病院", "国外競合施設", "Never Include"] {
            assert!(read(query).is_empty(), "{query}");
            assert!(
                archive.autocomplete(query).unwrap().hits.is_empty(),
                "{query}"
            );
        }
        for (query, expected) in [
            ("さっぽろ", "sapporo"),
            ("サッポロ", "sapporo"),
            ("さっぽろし", "sapporo"),
            ("Sapporo City", "sapporo"),
            ("東京都庁", "campus"),
            ("渋谷駅", "station"),
            ("海上日本施設", "offshore"),
            ("国内競合施設", "conflict"),
            ("国内国コードなし", "no-country"),
        ] {
            assert_eq!(read(query)[0].summary.id, expected, "{query}");
        }
        assert_eq!(
            read("埼玉県北足立郡伊奈町本町一丁目265")[0].summary.id,
            "address"
        );
        assert_eq!(read("伊奈町大字本町一丁目266")[0].summary.id, "address2");
        assert_eq!(read("本町一丁目265")[0].summary.id, "address");
        let town = read("伊奈町本町");
        assert_eq!(
            town[0].match_info.as_ref().unwrap().level,
            geo_core::MatchLevel::Town
        );
        assert_eq!(
            town[0].match_info.as_ref().unwrap().point_source,
            geo_core::PointSource::StreetRepresentative
        );
        let find = read("東京都");
        let doc = find[0].document.as_ref().unwrap();
        assert_eq!(doc.details.source_point, Some([139.5, 35.5]));
        assert_eq!(doc.details.land_bbox, Some([139.0, 35.0, 140.1, 36.0]));
        assert_eq!(doc.details.area_id.as_deref(), Some("tokyo-land"));
        assert_eq!(
            doc.details.representative_method,
            Some(geo_core::RepresentativeMethod::DivisionLandSurface)
        );
        assert_ne!(doc.details.source_point, Some(doc.summary.point));
        for (query, expected) in [
            ("東京都", "tokyo"),
            ("札幌市", "sapporo"),
            ("渋谷駅", "station"),
        ] {
            let inline = archive.autocomplete(query).unwrap();
            assert_budget(&inline);
            assert_eq!(inline.meta.io.document_reads, 0);
            assert_eq!(inline.hits[0].summary.id, expected);
            assert_eq!(inline.hits[0].summary, read(query)[0].summary);
        }
        let category = archive
            .search_with_focus("病院", Some([139.7, 35.65]))
            .unwrap();
        assert_budget(&category);
        assert_eq!(category.hits.len(), 1);
        assert_eq!(category.hits[0].summary.id, "domestic");
        assert_eq!(
            category.hits[0]
                .document
                .as_ref()
                .unwrap()
                .details
                .categories["hospital"],
            15
        );
    }

    #[test]
    fn v3_packed_categories_match_bruteforce_near_cell_edges() {
        let path = TempArchive::new();
        let mut rows = Vec::new();
        let mut expected = Vec::new();
        for i in 0..3100 {
            let id = format!("clinic-{i:04}");
            let base = match i % 3 {
                0 => [139.71, 35.66],
                1 => [139.72, 35.65],
                _ => [140.18, 36.41],
            };
            let point = [
                base[0] + (f64::from(i) - 1511.0) * 0.00000113,
                base[1] + f64::from(i % 31 - 15) * 0.000009,
            ];
            let status = match i % 25 {
                0 => "permanently_closed",
                1 => "temporarily_closed",
                _ => "open",
            };
            if status == "open" {
                expected.push((id.clone(), point));
            }
            rows.push(json!({"id":id,"type":"place","addresses":[{"country":"JP"}],
                "names":{"primary":"施設"},"operating_status":status,
                "basic_category":"pharmacy","taxonomy":{"primary":"pharmacy_and_drug_store","hierarchy":["health_care"]},
                "geometry":{"type":"Point","coordinates":point}}));
        }
        let sparse = [130.55, 31.60];
        expected.push(("isolated-pharmacy".into(), sparse));
        rows.push(
            json!({"id":"isolated-pharmacy","type":"place","names":{"primary":"離島薬局"},
            "basic_category":"pharmacy","geometry":{"type":"Point","coordinates":sparse}}),
        );
        let fixture = overture_schema::parse_fixtures(&json!(rows).to_string()).unwrap();
        build(&path.0, &fixture, "tree-test", Profile::Unified).unwrap();
        let archive = Ogx::open(&path.0).unwrap();
        let distances = |[lon, lat]: [f64; 2], [x, y]: [f64; 2]| {
            ((lat - y).to_radians() / 2.0).sin().powi(2)
                + lat.to_radians().cos()
                    * y.to_radians().cos()
                    * ((lon - x).to_radians() / 2.0).sin().powi(2)
        };
        for focus in [[139.71, 35.66], [139.719999, 35.65], sparse] {
            expected.sort_by(|(a, p), (b, q)| {
                distances(focus, *p)
                    .total_cmp(&distances(focus, *q))
                    .then(a.cmp(b))
            });
            let result = archive.search_with_focus("薬局", Some(focus)).unwrap();
            assert_budget(&result);
            assert!(!result.meta.truncated);
            let ids: Vec<_> = result
                .hits
                .iter()
                .map(|hit| hit.summary.id.as_str())
                .collect();
            let brute: Vec<_> = expected
                .iter()
                .take(10)
                .map(|(id, _)| id.as_str())
                .collect();
            assert_eq!(ids, brute, "focus = {focus:?}");
        }
    }
}
