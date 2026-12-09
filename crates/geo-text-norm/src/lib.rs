//! Text and address normalization shared by the index builder and WASM queries.

use serde::{Deserialize, Serialize};

pub fn normalize(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let folded: String = text.nfkc().flat_map(char::to_lowercase).collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaceNotation {
    Legacy,
    FoldKe,
}

impl PlaceNotation {
    pub fn fold(self, ch: char) -> char {
        // NFKC already maps half-width ｹ to ケ.
        match (self, ch) {
            (Self::FoldKe, 'ヶ') => 'ケ',
            _ => ch,
        }
    }

    pub fn compact(self, text: &str) -> String {
        normalize(text)
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .map(|ch| self.fold(ch))
            .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Town {
    pub id: String,
    pub name: String,
    /// From broadest to narrowest, excluding the town itself.
    pub municipality: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TownDictionary {
    entries: Vec<Town>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TownMatch<'a> {
    pub town: &'a Town,
    pub municipality_parts: usize,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Query<'a> {
    pub towns: Vec<TownMatch<'a>>,
    pub address_tokens: Option<Vec<String>>,
    pub original_tokens: Vec<String>,
    pub ambiguous: bool,
}

impl TownDictionary {
    pub fn entries(&self) -> &[Town] {
        &self.entries
    }

    pub fn new(mut entries: Vec<Town>) -> Self {
        for town in &mut entries {
            town.name = normalize(&town.name);
            town.municipality = town
                .municipality
                .iter()
                .map(|name| normalize(name))
                .filter(|name| !name.is_empty())
                .collect();
        }
        entries.retain(|town| !town.name.is_empty());
        entries.sort();
        entries.dedup();
        Self { entries }
    }

    pub fn analyze(&self, input: &str) -> Query<'_> {
        let normalized = normalize(input);
        let original_tokens = normalized.split_whitespace().map(str::to_owned).collect();
        let mut matches = Vec::new();
        let mut best = (0, 0);
        let mut partial = false;
        for town in &self.entries {
            for omitted in 0..=town.municipality.len() {
                let municipalities = &town.municipality[omitted..];
                let mut remaining = Some(normalized.as_str());
                for name in municipalities {
                    remaining = remaining
                        .and_then(|text| text.strip_prefix(name))
                        .map(str::trim_start);
                }
                let Some(remaining) = remaining else { continue };
                if !remaining.is_empty()
                    && town.name.starts_with(remaining)
                    && town.name != remaining
                {
                    partial = true;
                }
                let Some(tail) = remaining.strip_prefix(&town.name) else {
                    continue;
                };
                let rank = (municipalities.len(), town.name.chars().count());
                if rank < best {
                    continue;
                }
                if rank > best {
                    best = rank;
                    matches.clear();
                }
                matches.push((
                    TownMatch {
                        town,
                        municipality_parts: municipalities.len(),
                    },
                    tail,
                ));
                break;
            }
        }
        let address_tokens = matches.first().and_then(|(matched, tail)| {
            let tail = tail.trim();
            let mut tokens = matched.town.municipality
                [matched.town.municipality.len() - matched.municipality_parts..]
                .to_vec();
            tokens.push(matched.town.name.clone());
            if !tail.is_empty() {
                tokens.push(address_number(tail)?);
            }
            Some(tokens)
        });
        let ambiguous = partial
            || matches.len() > 1
            || matches
                .first()
                .is_some_and(|(entry, _)| entry.municipality_parts < entry.town.municipality.len());
        Query {
            towns: matches.into_iter().map(|(matched, _)| matched).collect(),
            address_tokens,
            original_tokens,
            ambiguous,
        }
    }
}

#[derive(Default)]
struct TrieNode {
    children: Vec<(char, u32)>,
    hits: Vec<(u32, u8)>, // (town_index, municipality_parts)
}

pub struct IndexedTownDictionary<'a> {
    entries: &'a [Town],
    nodes: Vec<TrieNode>,
}

impl<'a> IndexedTownDictionary<'a> {
    pub fn new(dict: &'a TownDictionary) -> Self {
        let mut nodes = vec![TrieNode::default()];
        let mut insert = |key: &str, town_idx: u32, muni_parts: u8| {
            let mut cur = 0_usize;
            for ch in key.chars().filter(|c| !c.is_whitespace()) {
                if let Ok(pos) = nodes[cur].children.binary_search_by_key(&ch, |&(c, _)| c) {
                    cur = nodes[cur].children[pos].1 as usize;
                } else {
                    let next = nodes.len() as u32;
                    nodes.push(TrieNode::default());
                    let pos = nodes[cur].children.partition_point(|&(c, _)| c < ch);
                    nodes[cur].children.insert(pos, (ch, next));
                    cur = next as usize;
                }
            }
            nodes[cur].hits.push((town_idx, muni_parts));
        };

        for (idx, town) in dict.entries().iter().enumerate() {
            let town_idx = idx as u32;
            for omitted in 0..=town.municipality.len() {
                let munis = &town.municipality[omitted..];
                let mut key = String::new();
                for m in munis {
                    key.push_str(m);
                }
                key.push_str(&town.name);
                insert(&key, town_idx, munis.len() as u8);
            }
        }
        Self {
            entries: dict.entries(),
            nodes,
        }
    }

    pub fn analyze(&self, input: &str) -> Query<'a> {
        let normalized = normalize(input);
        let original_tokens = normalized.split_whitespace().map(str::to_owned).collect();

        let mut matches: Vec<(TownMatch<'a>, &str)> = Vec::new();
        let mut best = (0_usize, 0_usize);
        let mut cur = 0_usize;
        let mut reached_end = true;

        for (byte_idx, ch) in normalized.char_indices() {
            if ch.is_whitespace() {
                continue;
            }
            let Ok(pos) = self.nodes[cur]
                .children
                .binary_search_by_key(&ch, |&(c, _)| c)
            else {
                reached_end = false;
                break;
            };
            cur = self.nodes[cur].children[pos].1 as usize;
            if !self.nodes[cur].hits.is_empty() {
                let tail = &normalized[byte_idx + ch.len_utf8()..];
                for &(town_idx, muni_parts) in &self.nodes[cur].hits {
                    let town = &self.entries[town_idx as usize];
                    let m_len = muni_parts as usize;
                    let rank = (m_len, town.name.chars().count());
                    if rank < best {
                        continue;
                    }
                    if rank > best {
                        best = rank;
                        matches.clear();
                    }
                    matches.push((
                        TownMatch {
                            town,
                            municipality_parts: m_len,
                        },
                        tail,
                    ));
                }
            }
        }

        let partial = reached_end && !self.nodes[cur].children.is_empty() && matches.is_empty();
        let address_tokens = matches.first().and_then(|(matched, tail)| {
            let tail = tail.trim();
            let mut tokens = matched.town.municipality
                [matched.town.municipality.len() - matched.municipality_parts..]
                .to_vec();
            tokens.push(matched.town.name.clone());
            if !tail.is_empty() {
                tokens.push(address_number(tail)?);
            }
            Some(tokens)
        });
        let ambiguous = partial
            || matches.len() > 1
            || matches
                .first()
                .is_some_and(|(entry, _)| entry.municipality_parts < entry.town.municipality.len());
        Query {
            towns: matches.into_iter().map(|(matched, _)| matched).collect(),
            address_tokens,
            original_tokens,
            ambiguous,
        }
    }
}

const PREFECTURES: &[&str] = &[
    "北海道",
    "青森県",
    "岩手県",
    "宮城県",
    "秋田県",
    "山形県",
    "福島県",
    "茨城県",
    "栃木県",
    "群馬県",
    "埼玉県",
    "千葉県",
    "東京都",
    "神奈川県",
    "新潟県",
    "富山県",
    "石川県",
    "福井県",
    "山梨県",
    "長野県",
    "岐阜県",
    "静岡県",
    "愛知県",
    "三重県",
    "滋賀県",
    "京都府",
    "大阪府",
    "兵庫県",
    "奈良県",
    "和歌山県",
    "鳥取県",
    "島根県",
    "岡山県",
    "広島県",
    "山口県",
    "徳島県",
    "香川県",
    "愛媛県",
    "高知県",
    "福岡県",
    "佐賀県",
    "長崎県",
    "熊本県",
    "大分県",
    "宮崎県",
    "鹿児島県",
    "沖縄県",
];

/// Candidate index terms for an unspaced, prefecture-qualified forward query.
pub fn split_concatenated_address(input: &str) -> Vec<Vec<String>> {
    if input.chars().any(char::is_whitespace) {
        return Vec::new();
    }
    let text = normalize(input);
    if text.contains(' ') {
        return Vec::new();
    }
    let Some((prefecture, rest)) = PREFECTURES
        .iter()
        .find_map(|&name| text.strip_prefix(name).map(|rest| (name, rest)))
    else {
        return Vec::new();
    };

    let mut candidates = Vec::new();
    for (end, suffix) in municipality_ends(rest, "市区郡町村") {
        let next_suffix = match suffix {
            '市' => "区",
            '郡' => "町村",
            _ => "",
        };
        let next = municipality_ends(&rest[end..], next_suffix)
            .next()
            .map(|(next, _)| end + next);
        let boundaries = next.into_iter().flat_map(|next| {
            [
                (&rest[..next], None, next),
                (&rest[..end], Some(&rest[end..next]), next),
            ]
        });
        for (municipality, subdivision, town_start) in
            boundaries.chain((suffix != '郡').then_some((&rest[..end], None, end)))
        {
            let tail = &rest[town_start..];
            if tail.is_empty() {
                continue;
            }
            let after_chome = tail.rfind("丁目").map_or(0, |i| i + "丁目".len());
            let number = tail
                .char_indices()
                .filter(|&(i, _)| i != 0 && i >= after_chome)
                .find_map(|(i, _)| normalize_address_number(&tail[i..]).map(|number| (i, number)));
            let mut terms = vec![prefecture.to_owned(), municipality.to_owned()];
            terms.extend(subdivision.map(str::to_owned));
            let town_end = number.as_ref().map_or(tail.len(), |(i, _)| *i);
            terms.push(tail[..town_end].to_owned());
            terms.extend(number.map(|(_, number)| number));
            if !candidates.contains(&terms) {
                candidates.push(terms);
                if candidates.len() == 4 {
                    return candidates;
                }
            }
        }
    }
    candidates
}

fn municipality_ends<'a>(text: &'a str, suffixes: &'a str) -> impl Iterator<Item = (usize, char)> {
    text.char_indices()
        .skip(1)
        .filter_map(move |(index, character)| {
            suffixes
                .contains(character)
                .then_some((index + character.len_utf8(), character))
        })
}

#[cfg(test)]
#[test]
fn splits_prefecture_qualified_addresses_into_index_terms() {
    for (query, terms) in [
        ("沖縄県石垣市字川平１２", "沖縄県 石垣市 字川平 12"),
        ("東京都渋谷区渋谷一丁目2", "東京都 渋谷区 渋谷一丁目 2"),
        ("東京都千代田区丸の内一丁目", "東京都 千代田区 丸の内一丁目"),
        ("千葉県市川市市川一丁目2", "千葉県 市川市 市川一丁目 2"),
        ("北海道札幌市北区北七条西2", "北海道 札幌市 北区 北七条西 2"),
        (
            "長野県北佐久郡軽井沢町大字長倉2",
            "長野県 北佐久郡 軽井沢町 大字長倉 2",
        ),
    ] {
        let candidates = split_concatenated_address(query);
        assert!(candidates.len() <= 4);
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.join(" ") == terms),
            "{query}: {candidates:?}"
        );
    }
    for query in ["札幌駅", "東京都 渋谷区 渋谷一丁目2", "東京駅", "東京都"] {
        assert!(split_concatenated_address(query).is_empty());
    }
}

/// Normalize a number whose address slot has already been identified.
pub fn normalize_address_number(input: &str) -> Option<String> {
    address_number(&normalize(input))
}

fn address_number(mut tail: &str) -> Option<String> {
    let mut groups = Vec::new();
    while !tail.is_empty() {
        let digits_end = tail
            .find(|character: char| {
                !character.is_ascii_digit()
                    && !"〇零一二三四五六七八九十百千万億".contains(character)
            })
            .unwrap_or(tail.len());
        let digits = &tail[..digits_end];
        groups.push(parse_number(digits)?.to_string());
        tail = tail[digits_end..].trim_start();
        if tail.is_empty() {
            break;
        }
        let separator = ["丁目", "番地", "番", "号", "の", "-", "‐", "−", "–", "—"]
            .into_iter()
            .find(|separator| tail.starts_with(separator))?;
        tail = tail[separator.len()..].trim_start();
        if ["丁目", "番地", "番", "号"].contains(&separator) {
            if let Some(rest) = tail.strip_prefix('の') {
                if rest.is_empty() {
                    return None;
                }
                tail = rest.trim_start();
            }
        }
        if tail.is_empty() && ["の", "-", "‐", "−", "–", "—"].contains(&separator) {
            return None;
        }
    }
    (!groups.is_empty()).then(|| groups.join("-"))
}

fn parse_number(digits: &str) -> Option<u64> {
    if digits.is_empty() {
        return None;
    }
    let mut total = 0_u64;
    let mut section = 0_u64;
    let mut number: Option<u64> = None;
    let mut small_limit = 10_000;
    let mut large_limit = u64::MAX;
    for character in digits.chars() {
        let digit = character.to_digit(10).or_else(|| match character {
            '零' => Some(0),
            _ => "〇一二三四五六七八九"
                .chars()
                .position(|c| c == character)
                .map(|n| n as u32),
        });
        if let Some(digit) = digit {
            number = Some(
                number
                    .unwrap_or(0)
                    .checked_mul(10)?
                    .checked_add(u64::from(digit))?,
            );
            continue;
        }
        let unit = match character {
            '十' => 10,
            '百' => 100,
            '千' => 1_000,
            '万' => 10_000,
            '億' => 100_000_000,
            _ => return None,
        };
        if unit < 10_000 {
            if unit >= small_limit {
                return None;
            }
            small_limit = unit;
            section = section.checked_add(number.take().unwrap_or(1).checked_mul(unit)?)?;
        } else {
            if unit >= large_limit {
                return None;
            }
            large_limit = unit;
            small_limit = 10_000;
            let value = section.checked_add(number.take().unwrap_or(0))?.max(1);
            total = total.checked_add(value.checked_mul(unit)?)?;
            section = 0;
        }
    }
    total.checked_add(section)?.checked_add(number.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary() -> TownDictionary {
        TownDictionary::new(
            [
                ("tokyo", "一番町", vec!["東京都", "千代田区"]),
                ("other", "一番町", vec!["前橋市"]),
                ("yotsuya", "四谷", vec!["新宿区"]),
                ("short", "四", vec!["新宿区"]),
                ("center", "センター北", vec!["横浜市", "都筑区"]),
            ]
            .into_iter()
            .map(|(id, name, municipalities)| Town {
                id: id.into(),
                name: name.into(),
                municipality: municipalities.into_iter().map(str::to_owned).collect(),
            })
            .collect(),
        )
    }

    #[test]
    fn nfkc_keeps_long_sound_mark_and_kanji() {
        assert_eq!(
            normalize(" ＡＢＣ　ｾﾝﾀｰ北 四谷 一番町 "),
            "abc センター北 四谷 一番町"
        );
    }

    #[test]
    fn address_place_notation_preserves_the_original_spans() {
        for ke in ['ケ', 'ヶ', 'ｹ'] {
            let query = format!("鎌{ke}谷市新鎌{ke}谷二丁目6番1号");
            let parsed = parse_address(&query, &TownDictionary::default());
            let item = parsed
                .hypotheses
                .iter()
                .find(|item| {
                    item.parents.len() == 1
                        && item.parents[0].key == "鎌ケ谷市"
                        && item
                            .street
                            .as_ref()
                            .is_some_and(|street| street.key == "新鎌ケ谷二丁目")
                        && item
                            .number
                            .as_ref()
                            .is_some_and(|number| number.index_key == "6")
                })
                .unwrap();
            assert_eq!(&query[item.parents[0].span.clone()], format!("鎌{ke}谷市"));
            assert_eq!(
                &query[item.street.as_ref().unwrap().span.clone()],
                format!("新鎌{ke}谷二丁目")
            );
            assert_eq!(&query[item.unmatched_tail.clone()], "1号");
        }
    }

    #[test]
    fn kyoto_directions_keep_both_street_hypotheses() {
        for prefecture in ["", "京都府"] {
            for (road, direction) in [
                ("寺町通御池", "上る"),
                ("寺町通り御池", "下る"),
                ("寺町通御池", "東入"),
                ("寺町通御池", "西入"),
                ("寺町通御池", "東入ル"),
                ("寺町通御池", "西入ル"),
                ("寺町通御池", "上がる"),
                ("寺町通御池", "下がる"),
                ("寺町通御池", "あがる"),
                ("寺町通御池", "さがる"),
            ] {
                let unstripped = format!("{road}{direction}上本能寺前町");
                let query = format!("{prefecture}京都市中京区{unstripped}488番地");
                let parsed = parse_address(&query, &TownDictionary::default());
                for expected in ["上本能寺前町", &unstripped] {
                    assert!(
                        parsed.hypotheses.iter().any(|item| {
                            item.parents
                                .iter()
                                .map(|part| part.key.as_str())
                                .collect::<String>()
                                == format!("{prefecture}京都市中京区")
                                && item.street.as_ref().is_some_and(|street| {
                                    street.key == expected
                                        && &query[street.span.clone()] == expected
                                })
                                && item
                                    .number
                                    .as_ref()
                                    .is_some_and(|number| number.index_key == "488")
                                && item.unmatched_tail.is_empty()
                        }),
                        "{query} / {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn chooses_longest_town_and_only_changes_address_slots() {
        let dictionary = dictionary();
        let full = dictionary.analyze("東京都千代田区一番町二丁目十二番地の三号");
        assert!(!full.ambiguous);
        assert_eq!(full.towns[0].town.id, "tokyo");
        assert_eq!(
            full.address_tokens.unwrap(),
            ["東京都", "千代田区", "一番町", "2-12-3"]
        );
        let omitted = dictionary.analyze("新宿区四谷三丁目");
        assert_eq!(omitted.address_tokens.unwrap(), ["新宿区", "四谷", "3"]);
        assert_eq!(
            dictionary.analyze("横浜市都筑区センター北").towns[0]
                .town
                .id,
            "center"
        );
    }

    #[test]
    fn uncertain_splits_keep_original_tokens_and_all_town_candidates() {
        let dictionary = dictionary();
        let ambiguous = dictionary.analyze("一番町二丁目");
        assert!(ambiguous.ambiguous);
        assert_eq!(ambiguous.towns.len(), 2);
        assert_eq!(ambiguous.address_tokens.unwrap(), ["一番町", "2"]);
        assert_eq!(ambiguous.original_tokens, ["一番町二丁目"]);
        let partial = dictionary.analyze("センター");
        assert!(partial.ambiguous);
        assert_eq!(partial.original_tokens, ["センター"]);
    }

    #[test]
    fn poi_numbers_are_literal_and_complex_address_numbers_are_scoped() {
        let dictionary = dictionary();
        for text in ["四谷三丁目ホテル１１", "ホテル一二三", "センター北第３ビル"]
        {
            let query = dictionary.analyze(text);
            assert!(query.address_tokens.is_none());
            assert_eq!(query.original_tokens, [normalize(text)]);
        }
        assert_eq!(
            normalize_address_number("二千三百四十五番地"),
            Some("2345".into())
        );
        assert_eq!(normalize_address_number("１－２－"), None);
    }
}

/// Address slots retain UTF-8 byte ranges in the original input, even when their index keys differ.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddressPart {
    pub key: String,
    pub span: std::ops::Range<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddressNumber {
    pub part: AddressPart,
    pub index_key: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddressHypothesis {
    pub parents: Vec<AddressPart>,
    pub street: Option<AddressPart>,
    pub number: Option<AddressNumber>,
    pub unmatched_tail: std::ops::Range<usize>,
    pub alias: bool,
    pub street_prefix: bool,
}

#[derive(Clone, Debug)]
pub struct AddressQuery {
    pub postcode: Option<AddressPart>,
    pub administrative: Vec<Vec<AddressPart>>,
    pub hypotheses: Vec<AddressHypothesis>,
}

struct AddressView<'a> {
    original: &'a str,
    compact: String,
    chars: Vec<(usize, std::ops::Range<usize>)>,
    notation: PlaceNotation,
}

impl<'a> AddressView<'a> {
    fn new(original: &'a str, notation: PlaceNotation) -> Self {
        use unicode_normalization::char::{
            canonical_combining_class, compose, decompose_compatible,
        };

        let mut decomposed = Vec::new();
        for (start, ch) in original.char_indices() {
            decompose_compatible(ch, |part| {
                decomposed.push((part, start..start + ch.len_utf8()));
            });
        }
        for marks in decomposed.split_mut(|(ch, _)| canonical_combining_class(*ch) == 0) {
            marks.sort_by_key(|(ch, _)| canonical_combining_class(*ch));
        }
        let mut folded: Vec<(char, std::ops::Range<usize>)> = Vec::new();
        let mut starter: Option<usize> = None;
        let mut previous_class = 0;
        for (ch, span) in decomposed {
            let class = canonical_combining_class(ch);
            if let Some(i) = starter
                && (previous_class == 0 || previous_class < class)
                && let Some(joined) = compose(folded[i].0, ch)
            {
                let (letter, range) = &mut folded[i];
                *letter = joined;
                range.start = range.start.min(span.start);
                range.end = range.end.max(span.end);
                continue;
            }
            if class == 0 {
                starter = Some(folded.len());
            }
            previous_class = class;
            folded.push((ch, span));
        }
        let mut compact = String::new();
        let mut chars = Vec::new();
        for (ch, span) in folded {
            if !ch.is_whitespace() {
                chars.push((compact.len(), span));
                compact.push(notation.fold(ch.to_ascii_lowercase()));
            }
        }
        Self {
            original,
            compact,
            chars,
            notation,
        }
    }

    fn span(&self, start: usize, end: usize) -> std::ops::Range<usize> {
        let start = self.chars.partition_point(|(pos, _)| *pos < start);
        let end = self.chars.partition_point(|(pos, _)| *pos < end);
        let mut spans = self.chars[start..end].iter().map(|(_, span)| span);
        let Some(first) = spans.next() else {
            return self.original.len()..self.original.len();
        };
        spans.fold(first.clone(), |range, span| {
            range.start.min(span.start)..range.end.max(span.end)
        })
    }

    fn gap(&self, at: usize) -> bool {
        let i = self.chars.partition_point(|(pos, _)| *pos < at);
        i > 0
            && self
                .chars
                .get(i)
                .is_some_and(|(_, span)| self.chars[i - 1].1.end < span.start)
    }

    fn part(&self, start: usize, end: usize, key: impl Into<String>) -> AddressPart {
        AddressPart {
            key: key.into(),
            span: self.span(start, end),
        }
    }

    fn dictionary_key<'b>(&self, name: &'b str) -> std::borrow::Cow<'b, str> {
        match self.notation {
            PlaceNotation::Legacy => name.into(),
            PlaceNotation::FoldKe => self.notation.compact(name).into(),
        }
    }
}

pub fn parse_address(input: &str, dictionary: &TownDictionary) -> AddressQuery {
    parse_address_with_notation(input, dictionary, PlaceNotation::FoldKe)
}

pub fn parse_address_with_notation(
    input: &str,
    dictionary: &TownDictionary,
    notation: PlaceNotation,
) -> AddressQuery {
    let view = AddressView::new(input, notation);
    if let Some((start, postcode)) = postcode_prefix(&view) {
        let mut query = address_hypotheses(&view, start, dictionary);
        if !query.hypotheses.is_empty()
            || notation == PlaceNotation::FoldKe && !query.administrative.is_empty()
        {
            query.postcode = Some(postcode);
            return query;
        }
    }
    address_hypotheses(&view, 0, dictionary)
}

fn postcode_prefix(view: &AddressView<'_>) -> Option<(usize, AddressPart)> {
    let text = view.compact.as_str();
    let marker = text
        .starts_with('〒')
        .then_some('〒'.len_utf8())
        .unwrap_or(0);
    let first = text.get(marker..marker + 3)?;
    if !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let separator = text[marker + 3..]
        .chars()
        .next()
        .filter(|&ch| number_separator(ch) && ch != 'の');
    let second_start = marker + 3 + separator.map_or(0, char::len_utf8);
    let end = second_start + 4;
    let second = text.get(second_start..end)?;
    if !second.bytes().all(|b| b.is_ascii_digit())
        || text[end..].is_empty()
        || (marker == 0 && separator.is_none() && !view.gap(marker + 3) && !view.gap(end))
        || text[end..].starts_with(|ch: char| ch.is_ascii_alphanumeric())
    {
        return None;
    }
    Some((end, view.part(0, end, format!("{first}{second}"))))
}

fn address_hypotheses(
    view: &AddressView<'_>,
    start: usize,
    dictionary: &TownDictionary,
) -> AddressQuery {
    let text = &view.compact;
    let prefecture = PREFECTURES
        .iter()
        .copied()
        .find(|pref| text[start..].starts_with(pref));
    let admin_start = start + prefecture.map_or(0, str::len);
    let prefix: Vec<_> = prefecture
        .map(|pref| view.part(start, admin_start, pref))
        .into_iter()
        .collect();
    let mut boundaries = Vec::new();
    for (end, suffix) in administrative_ends(text, admin_start, "市区郡町村") {
        let rest = match suffix {
            '郡' => "町村",
            '市' => "区",
            _ => "",
        };
        for (next, _) in administrative_ends(text, end, rest) {
            let mut parts = prefix.clone();
            parts.push(view.part(admin_start, end, &text[admin_start..end]));
            parts.push(view.part(end, next, &text[end..next]));
            boundaries.push((next, parts));
        }
        if suffix != '郡' {
            let mut parts = prefix.clone();
            parts.push(view.part(admin_start, end, &text[admin_start..end]));
            boundaries.push((end, parts));
        }
    }
    if !prefix.is_empty() && admin_start == text.len() {
        boundaries.push((admin_start, prefix));
    }
    // Disambiguate with the index. Prefer explicit boundaries and keep the shortest
    // municipality first within each grammar branch.
    boundaries.sort_by_key(|(end, parents)| {
        (
            !view.gap(*end),
            parents
                .iter()
                .find(|part| !PREFECTURES.contains(&part.key.as_str()))
                .map_or(0, |part| part.span.end),
            std::cmp::Reverse(parents.len()),
            *end,
        )
    });
    let mut hypotheses = Vec::new();
    for (end, parents) in &boundaries {
        if *end == text.len() {
            hypotheses.push(hypothesis(view, parents, None, None, *end, false));
        } else {
            if view.notation == PlaceNotation::FoldKe
                && matches!(prefecture, None | Some("京都府"))
                && let [city, ward] = &parents[usize::from(prefecture.is_some())..]
                && city.key == "京都市"
                && ward.key.ends_with('区')
                && let Some(town) = kyoto_town_start(text, *end)
            {
                street_hypotheses(view, parents, town, &mut hypotheses);
            }
            street_hypotheses(view, parents, *end, &mut hypotheses);
        }
    }
    if !dictionary.entries().is_empty() {
        for town in dictionary.entries() {
            let mut end = start;
            let mut parents = Vec::new();
            for name in &town.municipality {
                let name = view.dictionary_key(name);
                if text[end..].starts_with(name.as_ref()) {
                    parents.push(view.part(end, end + name.len(), name.as_ref()));
                    end += name.len();
                }
            }
            let name = view.dictionary_key(&town.name);
            if text[end..].starts_with(name.as_ref()) {
                let street_end = end + name.len();
                let digit_end = numeric_end(view, street_end);
                if street_end == text.len() || digit_end > street_end {
                    street_hypotheses(view, &parents, end, &mut hypotheses);
                }
                if digit_end > street_end
                    && &text[digit_end..] == "丁目"
                    && let Some(index_key) = normalize_address_number(&text[street_end..digit_end])
                {
                    let mut sample = hypothesis(
                        view,
                        &parents,
                        Some(view.part(end, street_end, name.as_ref())),
                        Some(AddressNumber {
                            part: view.part(street_end, digit_end, &text[street_end..digit_end]),
                            index_key,
                        }),
                        text.len(),
                        true,
                    );
                    sample.alias = true;
                    hypotheses.push(sample);
                }
            }
        }
    }
    let mut unique = Vec::new();
    for item in hypotheses {
        if !unique.contains(&item) {
            unique.push(item);
        }
    }
    AddressQuery {
        postcode: None,
        administrative: boundaries.into_iter().map(|(_, parents)| parents).collect(),
        hypotheses: unique,
    }
}

fn kyoto_town_start(text: &str, start: usize) -> Option<usize> {
    let street = text[start..].find('通')?;
    if street == 0 || text[start..start + street].chars().any(|ch| ch.is_ascii()) {
        return None;
    }
    let direction_start = start + street + '通'.len_utf8();
    text[direction_start..]
        .char_indices()
        .take_while(|&(_, ch)| !ch.is_ascii())
        .find_map(|(offset, _)| {
            let at = direction_start + offset;
            let town = [
                "東入ル",
                "西入ル",
                "上がる",
                "下がる",
                "あがる",
                "さがる",
                "上る",
                "下る",
                "東入",
                "西入",
            ]
            .into_iter()
            .find_map(|direction| text[at..].strip_prefix(direction))?;
            town.starts_with(|ch: char| !ch.is_ascii())
                .then_some(text.len() - town.len())
        })
}

fn administrative_ends<'a>(
    text: &'a str,
    start: usize,
    suffixes: &'a str,
) -> impl Iterator<Item = (usize, char)> + 'a {
    text[start..]
        .char_indices()
        .take_while(|&(_, ch)| !ch.is_ascii() && ch != '〒')
        .skip(1)
        .filter_map(move |(at, ch)| {
            suffixes
                .contains(ch)
                .then_some((start + at + ch.len_utf8(), ch))
        })
}

fn hypothesis(
    view: &AddressView<'_>,
    parents: &[AddressPart],
    street: Option<AddressPart>,
    number: Option<AddressNumber>,
    consumed: usize,
    street_prefix: bool,
) -> AddressHypothesis {
    let tail = view.span(consumed, view.compact.len()).start;
    AddressHypothesis {
        parents: parents.to_vec(),
        street,
        number,
        unmatched_tail: tail..view.original.len(),
        alias: false,
        street_prefix,
    }
}

fn numeric_end(view: &AddressView<'_>, start: usize) -> usize {
    view.compact[start..]
        .char_indices()
        .take_while(|&(at, ch)| {
            (at == 0 || !view.gap(start + at))
                && (ch.is_ascii_digit() || "〇零一二三四五六七八九十百千万億".contains(ch))
        })
        .last()
        .map_or(start, |(at, ch)| start + at + ch.len_utf8())
}

fn kanji_chome(number: &str) -> Option<String> {
    const DIGITS: [&str; 10] = ["", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    let n = usize::try_from(parse_number(number)?).ok()?;
    match n {
        1..=9 => Some(DIGITS[n].to_owned()),
        10..=99 => {
            let tens = if n < 20 { "" } else { DIGITS[n / 10] };
            Some(format!("{tens}十{}", DIGITS[n % 10]))
        }
        _ => None,
    }
}

fn number_separator(ch: char) -> bool {
    matches!(ch, '-' | '‐' | '‑' | '−' | '–' | '—' | 'の')
}

fn street_hypotheses(
    view: &AddressView<'_>,
    parents: &[AddressPart],
    start: usize,
    out: &mut Vec<AddressHypothesis>,
) {
    let text = view.compact.as_str();
    let tail = &text[start..];
    let leading_digits = numeric_end(view, start);
    if leading_digits > start && leading_digits == text.len() {
        return;
    }
    let first = out.len();
    if let Some((at, _)) = tail.match_indices("丁目").find(|(at, _)| {
        *at > 0
            && tail[..*at]
                .ends_with(|ch: char| ch.is_ascii_digit() || "一二三四五六七八九十".contains(ch))
    }) {
        let digits = tail[..at].trim_end_matches(|ch: char| ch.is_ascii_digit());
        let end = start + at + "丁目".len();
        let raw = &text[start..end];
        let street = if let Some((base, digits_at)) = grid_street(view, start)
            && numeric_end(view, digits_at) == start + at
        {
            kanji_chome(&text[digits_at..start + at]).map(|chome| format!("{base}{chome}丁目"))
        } else {
            kanji_chome(&tail[digits.len()..at]).map(|chome| format!("{digits}{chome}丁目"))
        };
        let key = street.as_deref().unwrap_or(raw);
        add_number_hypotheses(view, parents, view.part(start, end, key), end, out);
        if key != raw {
            add_number_hypotheses(view, parents, view.part(start, end, raw), end, out);
        }
    } else if let Some((base, digits_at)) = grid_street(view, start) {
        let end = numeric_end(view, digits_at);
        if digits_at == text.len() {
            out.push(hypothesis(
                view,
                parents,
                Some(view.part(start, digits_at, &base)),
                None,
                end,
                true,
            ));
        } else if let Some(chome) = kanji_chome(&text[digits_at..end]) {
            let number_at = text[end..]
                .chars()
                .next()
                .filter(|&ch| number_separator(ch))
                .map_or(end, |ch| end + ch.len_utf8());
            add_number_hypotheses(
                view,
                parents,
                view.part(start, end, format!("{base}{chome}丁目")),
                number_at,
                out,
            );
        }
        if digits_at < text.len() {
            add_number_hypotheses(
                view,
                parents,
                view.part(start, digits_at, &base),
                digits_at,
                out,
            );
        }
    } else if let Some(at) = tail
        .find(|ch: char| ch.is_ascii_digit())
        .filter(|&at| at > 0)
    {
        let digits_at = start + at;
        let digits_end = numeric_end(view, digits_at);
        if let Some(separator) = text[digits_end..]
            .chars()
            .next()
            .filter(|&ch| number_separator(ch))
            && let Some(chome) = kanji_chome(&text[digits_at..digits_end])
        {
            let next = digits_end + separator.len_utf8();
            if numeric_end(view, next) > next {
                let keys = [
                    format!("{}{chome}丁目", &text[start..digits_at]),
                    format!(
                        "{}{}丁目",
                        &text[start..digits_at],
                        &text[digits_at..digits_end]
                    ),
                ];
                for key in keys {
                    add_number_hypotheses(
                        view,
                        parents,
                        view.part(start, digits_end, key),
                        next,
                        out,
                    );
                }
            }
        }
        add_number_hypotheses(
            view,
            parents,
            view.part(start, digits_at, &text[start..digits_at]),
            digits_at,
            out,
        );
    } else {
        add_number_hypotheses(
            view,
            parents,
            view.part(start, text.len(), tail),
            text.len(),
            out,
        );
    }
    let aliases: Vec<_> = out[first..]
        .iter()
        .flat_map(|item| {
            let street = item.street.as_ref().unwrap();
            let keys = if let Some(name) = street
                .key
                .strip_prefix("大字")
                .or_else(|| street.key.strip_prefix('字'))
            {
                vec![name.to_owned()]
            } else {
                vec![format!("大字{}", street.key), format!("字{}", street.key)]
            };
            keys.into_iter()
                .filter(|key| !key.is_empty())
                .map(|key| {
                    let mut item = item.clone();
                    item.street.as_mut().unwrap().key = key;
                    item.alias = true;
                    item
                })
                .collect::<Vec<_>>()
        })
        .collect();
    out.extend(aliases);
}

/// Grid streets use direction + row + 条 + direction + chome.
fn grid_street(view: &AddressView<'_>, start: usize) -> Option<(String, usize)> {
    let text = view.compact.as_str();
    let dir = text[start..]
        .chars()
        .next()
        .filter(|&ch| "東西南北".contains(ch))?;
    let digits = start + dir.len_utf8();
    let end = numeric_end(view, digits);
    let row = kanji_chome(&text[digits..end])?;
    let cross = text[end..]
        .strip_prefix('条')?
        .chars()
        .next()
        .filter(|&ch| "東西南北".contains(ch))?;
    Some((
        format!("{dir}{row}条{cross}"),
        end + "条".len() + cross.len_utf8(),
    ))
}

fn add_number_hypotheses(
    view: &AddressView<'_>,
    parents: &[AddressPart],
    street: AddressPart,
    start: usize,
    out: &mut Vec<AddressHypothesis>,
) {
    let text = view.compact.as_str();
    if start == text.len() {
        out.push(hypothesis(view, parents, Some(street), None, start, false));
        return;
    }
    let first = numeric_end(view, start);
    if first == start {
        return;
    }
    let mut end = first;
    let mut block_end = first;
    loop {
        let suffix = ["番地", "番", "号"]
            .into_iter()
            .find(|suffix| text[end..].starts_with(suffix));
        if let Some(suffix) = suffix {
            end += suffix.len();
        }
        let next = text[end..]
            .chars()
            .next()
            .filter(|&ch| number_separator(ch))
            .map_or(end, |ch| end + ch.len_utf8());
        let digits_end = numeric_end(view, next);
        if digits_end == next || (next == end && suffix.is_none()) || suffix == Some("号") {
            if end == first && !view.gap(end) {
                // Preserve an attached alphanumeric house number for an exact raw try.
                let letters = text[end..]
                    .bytes()
                    .take_while(u8::is_ascii_alphanumeric)
                    .count();
                if letters > 0 {
                    end += letters;
                    block_end = end;
                }
            }
            break;
        }
        if block_end == first && suffix.is_some() {
            block_end = end;
        }
        end = digits_end;
    }
    if end != first && matches!(&text[first..end], "番" | "番地" | "号") {
        block_end = end;
    }
    let mut push = |end: usize, consumed: usize| {
        let raw = &text[start..end];
        let index_key = normalize_address_number(raw).unwrap_or_else(|| raw.to_owned());
        out.push(hypothesis(
            view,
            parents,
            Some(street.clone()),
            Some(AddressNumber {
                part: view.part(start, end, raw),
                index_key,
            }),
            consumed,
            false,
        ));
    };
    push(end, end);
    if end > block_end {
        let consumed = text[block_end..]
            .chars()
            .next()
            .filter(|&ch| number_separator(ch))
            .map_or(block_end, |ch| block_end + ch.len_utf8());
        push(block_end, consumed);
    }
}
