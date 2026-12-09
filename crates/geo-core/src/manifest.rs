use crate::{Header, IndexRefs};
use overture_schema::Attribution;
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Unified,
    Isolated,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionKind {
    Unified,
    Odbl,
    NonOdbl,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AreaSelection {
    pub division_id: String,
    pub selected_area_id: String,
    pub other_area_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Section {
    pub kind: SectionKind,
    pub attribution: Attribution,
    pub index: IndexRefs,
    pub offsets: [u64; 2],
    #[serde(default)]
    pub selected_areas: Vec<AreaSelection>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Manifest {
    pub format_version: u32,
    pub profile: Profile,
    pub release_id: String,
    pub perspective_country: Option<String>,
    #[serde(default)]
    pub country_filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalizer_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taxonomy_version: Option<String>,
    pub sections: Vec<Section>,
}

impl Manifest {
    pub fn validate(&self, header: Header, length: u64) -> io::Result<()> {
        let expected: &[_] = match self.profile {
            Profile::Unified => &[SectionKind::Unified],
            Profile::Isolated => &[SectionKind::NonOdbl, SectionKind::Odbl],
        };
        if self
            .sections
            .iter()
            .map(|section| section.kind)
            .ne(expected.iter().copied())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid OGX section kinds",
            ));
        }
        header.validate(
            length,
            self.format_version,
            self.normalizer_version,
            self.taxonomy_version.as_deref(),
            self.sections.iter().map(|s| (s.offsets, &s.index)),
        )
    }

    pub fn ranges(&self) -> Vec<[u64; 2]> {
        self.sections
            .iter()
            .map(|section| section.offsets)
            .collect()
    }
}
