//! Browser-local ranking preferences applied after shared search and filtering.

use crate::categories;
use crate::results::{Priority, SearchResult, Template, host_of};

const WINDOW: usize = 12;
const RANKS: [u32; WINDOW] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
const K: f64 = 10.0;
const BONUS: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Topic {
    Tech,
    Science,
    News,
    Community,
    Reference,
    Media,
}

pub const TOPICS: [(&str, &str); 6] = [
    ("tech", "Software & engineering"),
    ("science", "Science & research"),
    ("news", "News & current events"),
    ("community", "Community & Q&A"),
    ("reference", "Reference & public resources"),
    ("media", "Images, video & music"),
];
pub const LICENSES: &[&str] = &[
    "",
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "MPL-2.0",
    "GPL-3.0-only",
    "AGPL-3.0-only",
    "CC0-1.0",
    "CC-BY-4.0",
    "CC-BY-SA-4.0",
    "ODbL-1.0",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Profile {
    pub priorities: [i8; TOPICS.len()],
    pub automatic: bool,
    pub license: &'static str,
}

impl Profile {
    pub fn parse(value: &str) -> Option<Self> {
        let (flags, license) = value.split_once(':')?;
        let (automatic, priorities) = flags.as_bytes().split_first()?;
        let mut profile = Self {
            automatic: match automatic {
                b'1' => true,
                b'0' => false,
                _ => return None,
            },
            license: LICENSES.iter().copied().find(|&name| name == license)?,
            ..Self::default()
        };
        if priorities.len() != TOPICS.len() {
            return None;
        }
        for (level, byte) in profile.priorities.iter_mut().zip(priorities) {
            *level = match byte {
                b'+' => 1,
                b'=' => 0,
                b'-' => -1,
                _ => return None,
            };
        }
        Some(profile)
    }

    pub fn encode(self) -> String {
        let mut flags = String::from(if self.automatic { "1" } else { "0" });
        flags.extend(self.priorities.map(|v| match v {
            1 => '+',
            -1 => '-',
            _ => '=',
        }));
        format!("{flags}:{}", self.license)
    }
}

pub fn license_label(result: &SearchResult) -> String {
    // Source API terms do not describe the destination page.
    let metadata = &result.metadata;
    let Some(label) = metadata
        .get("license")
        .or_else(|| metadata.get("license_name"))
    else {
        return String::new();
    };
    let label = label.trim();
    if label.is_empty()
        || label.eq_ignore_ascii_case("NOASSERTION")
        || label.eq_ignore_ascii_case("NONE")
    {
        return String::new();
    }
    let lower = label.to_ascii_lowercase();
    match lower.as_str() {
        "by" | "by-sa" | "by-nc" | "by-nd" | "by-nc-sa" | "by-nc-nd" | "cc0" => {
            let mut id = if lower == "cc0" {
                "CC0".to_owned()
            } else {
                format!("CC-{}", lower.to_ascii_uppercase())
            };
            if let Some(version) = metadata
                .get("license_version")
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
            {
                id.push('-');
                id.push_str(version);
            }
            return id;
        }
        _ => {}
    }
    // Normalize space-separated Creative Commons tags such as Wikimedia Commons "CC BY-SA 4.0".
    let parts: Vec<&str> = label.split_whitespace().collect();
    match parts.as_slice() {
        [cc, kind, version]
            if cc.eq_ignore_ascii_case("CC")
                && matches!(
                    kind.to_ascii_lowercase().as_str(),
                    "by" | "by-sa" | "by-nc" | "by-nd" | "by-nc-sa" | "by-nc-nd"
                ) =>
        {
            format!("CC-{}-{version}", kind.to_ascii_uppercase())
        }
        [cc0, version] if cc0.eq_ignore_ascii_case("CC0") => format!("CC0-{version}"),
        _ => label.to_owned(),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct History([u8; TOPICS.len()]);

impl History {
    pub fn parse(value: &str) -> Option<Self> {
        if value.len() != TOPICS.len() * 2 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut history = Self::default();
        for (i, count) in history.0.iter_mut().enumerate() {
            *count = u8::from_str_radix(&value[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(history)
    }

    pub fn encode(self) -> String {
        use std::fmt::Write;
        let mut value = String::with_capacity(TOPICS.len() * 2);
        for count in self.0 {
            write!(value, "{count:02x}").unwrap();
        }
        value
    }

    fn observe(&mut self, topics: &[Option<Topic>]) {
        for count in &mut self.0 {
            *count = (u16::from(*count) * 3 / 4) as u8;
        }
        for (&topic, vote) in topics.iter().zip([24, 16, 12, 8, 4]) {
            if let Some(topic) = topic {
                let count = &mut self.0[topic as usize];
                *count = count.saturating_add(vote);
            }
        }
    }
}

fn topic(result: &SearchResult, host: &str) -> Option<Topic> {
    use Topic::*;
    match result.category.as_str() {
        categories::IT | categories::REPOSITORIES | categories::PACKAGES | categories::CODE => {
            return Some(Tech);
        }
        categories::IMAGES | categories::VIDEOS | categories::MUSIC => return Some(Media),
        categories::MAP | "reference" => return Some(Reference),
        categories::SCIENCE => return Some(Science),
        categories::NEWS => return Some(News),
        categories::SOCIAL_MEDIA | categories::QA => return Some(Community),
        _ => {}
    }
    // General engines also return specialist sources.
    let mut domain = host;
    loop {
        match domain {
            "wikipedia.org" | "wiktionary.org" | "go.jp" | "gov" | "britannica.com" => {
                return Some(Reference);
            }
            "youtube.com" | "vimeo.com" | "commons.wikimedia.org" | "soundcloud.com" => {
                return Some(Media);
            }
            "github.com"
            | "gitlab.com"
            | "docs.rs"
            | "rust-lang.org"
            | "developer.mozilla.org"
            | "crates.io"
            | "qiita.com"
            | "zenn.dev"
            | "pypi.org"
            | "npmjs.com" => return Some(Tech),
            "arxiv.org"
            | "doi.org"
            | "pubmed.ncbi.nlm.nih.gov"
            | "nature.com"
            | "science.org"
            | "jstage.jst.go.jp"
            | "semanticscholar.org"
            | "ac.jp" => return Some(Science),
            "news.google.com" | "news.yahoo.co.jp" | "reuters.com" | "apnews.com" | "bbc.com"
            | "nikkei.com" | "asahi.com" | "nhk.or.jp" => return Some(News),
            "stackoverflow.com"
            | "stackexchange.com"
            | "reddit.com"
            | "news.ycombinator.com"
            | "chiebukuro.yahoo.co.jp"
            | "quora.com" => return Some(Community),
            _ => domain = domain.split_once('.')?.1,
        }
    }
}

fn scores(weights: &[f64], out: &mut [f64]) {
    #[cfg(feature = "native-kernels")]
    crate::native_kernels::rrf_score_batch_f64(&RANKS, weights, &[1.0; WINDOW], K, out);
    #[cfg(not(feature = "native-kernels"))]
    for ((dst, weight), rank) in out.iter_mut().zip(weights).zip(RANKS) {
        *dst = weight / (K + f64::from(rank));
    }
}

/// Returns the next history using the original order to avoid self-reinforcement.
pub fn rerank(profile: Profile, history: History, results: &mut [SearchResult]) -> History {
    let n = results.len().min(WINDOW);
    if profile == Profile::default() || n == 0 {
        return history;
    }
    let mut topics = [None; WINDOW];
    let mut hosts: [String; WINDOW + 1] = std::array::from_fn(|_| String::new());
    let mut weights = [1.0; WINDOW];
    for (i, result) in results[..n].iter().enumerate() {
        hosts[i] = host_of(&result.url).unwrap_or_default();
        topics[i] = topic(result, &hosts[i]);
        let mut affinity = topics[i].map_or(0.0, |t| {
            let explicit = profile.priorities[t as usize];
            if explicit == 0 && profile.automatic {
                f64::from(history.0[t as usize].min(64)) / 64.0
            } else {
                f64::from(explicit)
            }
        });
        if !profile.license.is_empty()
            && license_label(result).eq_ignore_ascii_case(profile.license)
        {
            affinity += 1.0;
        }
        weights[i] += BONUS * affinity.clamp(-1.0, 1.0);
    }
    if let Some(after) = results.get(n) {
        hosts[n] = host_of(&after.url).unwrap_or_default();
    }
    let mut next = history;
    if profile.automatic {
        next.observe(&topics[..n]);
    }
    if weights[..n].iter().all(|w| *w == weights[0]) {
        return next;
    }
    let mut original = RANKS;
    let mut rank = [0.0; WINDOW];
    scores(&weights[..n], &mut rank[..n]);
    let movable = |r: &SearchResult| {
        r.priority == Priority::Medium
            && r.template != Template::KeyValue
            && r.score.is_finite()
            && r.score > 0.0
    };
    // Keep direct hits, clear relevance gaps and existing host separation intact.
    for i in 1..n {
        let mut j = i;
        while j > 0 && i - j < 2 && rank[j] > rank[j - 1] {
            let (a, b) = (&results[j - 1], &results[j]);
            if hosts[j].is_empty()
                || hosts[j - 1].is_empty()
                || !movable(a)
                || !movable(b)
                || b.score < a.score * 0.8
                || j + 1 > original[j - 1] as usize + 2
                || (hosts[j] != hosts[j - 1]
                    && ((j >= 2 && hosts[j - 2] == hosts[j])
                        || (j + 1 < results.len() && hosts[j + 1] == hosts[j - 1])))
            {
                break;
            }
            results.swap(j - 1, j);
            original.swap(j - 1, j);
            rank.swap(j - 1, j);
            hosts.swap(j - 1, j);
            j -= 1;
        }
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(host: &str) -> SearchResult {
        SearchResult {
            url: format!("https://{host}/page"),
            score: 1.0,
            ..Default::default()
        }
    }

    #[test]
    fn profile_and_history_round_trip_and_reject_invalid_data() {
        let profile = Profile {
            priorities: [1, -1, 0, 0, 1, -1],
            automatic: true,
            license: "Apache-2.0",
        };
        assert_eq!(Profile::parse(&profile.encode()), Some(profile));
        for bad in ["1======:fake", "2======:", "1:", "1xyz123:MIT"] {
            assert_eq!(Profile::parse(bad), None);
        }
        let history = History([0, 1, 2, 99, 128, 255]);
        assert_eq!(History::parse(&history.encode()), Some(history));
        for bad in ["", "fffffffffffff", "1234567890zz", "あいうえ"] {
            assert_eq!(History::parse(bad), None);
        }
    }

    #[test]
    fn automatic_uses_earlier_unadjusted_pages_and_forgets_old_topics() {
        let profile = Profile {
            automatic: true,
            ..Default::default()
        };
        let baseline = [hit("example.com"), hit("docs.rs")];
        let mut page = baseline.clone();
        let mut learned = History::default();
        for _ in 0..6 {
            page.clone_from(&baseline);
            learned = rerank(profile, learned, &mut page);
        }
        assert_eq!(page[0].url, baseline[1].url);
        let mut expected = History::default();
        for _ in 0..6 {
            expected.observe(&[None, Some(Topic::Tech)]);
        }
        assert_eq!(learned, expected);
        for _ in 0..32 {
            learned = rerank(profile, learned, &mut [hit("example.com")]);
        }
        assert_eq!(learned, History::default());
        let mut neutral = baseline.clone();
        rerank(profile, learned, &mut neutral);
        assert_eq!(neutral[0].url, baseline[0].url);
    }

    #[test]
    fn explicit_topics_override_learning_and_respect_boundaries() {
        let profile = Profile {
            priorities: [-1, 1, 0, 0, 0, 0],
            automatic: true,
            ..Default::default()
        };
        let mut page = [hit("github.com"), hit("export.arxiv.org")];
        let history = History([255, 0, 0, 0, 0, 0]);
        rerank(profile, history, &mut page);
        assert!(page[0].url.contains("arxiv.org"));
        let mut pinned = hit("github.com");
        pinned.priority = Priority::High;
        let mut guarded = [pinned, hit("arxiv.org")];
        rerank(profile, history, &mut guarded);
        assert_eq!(guarded[0].priority, Priority::High);
        for score in [0.0, 0.01, f64::NAN, f64::INFINITY] {
            let mut page = [hit("example.com"), hit("arxiv.org")];
            page[1].score = score;
            rerank(profile, history, &mut page);
            assert!(page[0].url.contains("example.com"));
        }
        let mut page = [hit("arxiv.org"), hit("example.com"), hit("arxiv.org")];
        rerank(profile, history, &mut page);
        assert!(page[1].url.contains("example.com"));
        assert_eq!(topic(&hit("a"), "notgithub.com"), None);
    }

    #[test]
    fn item_licenses_match_exactly_and_source_terms_are_ignored() {
        let profile = Profile {
            license: "CC-BY-SA-4.0",
            ..Default::default()
        };
        let mut page = [hit("example.com"), hit("example.org")];
        page[1]
            .metadata
            .insert("source_license".into(), profile.license.into());
        assert!(license_label(&page[1]).is_empty());
        page[1].metadata.insert("license".into(), "by-sa".into());
        page[1]
            .metadata
            .insert("license_version".into(), "3.0".into());
        rerank(profile, History::default(), &mut page);
        assert!(page[0].url.contains("example.com"));
        page[1]
            .metadata
            .insert("license_version".into(), "4.0".into());
        rerank(profile, History::default(), &mut page);
        assert_eq!(license_label(&page[0]), profile.license);

        // Wikimedia Commons space-separated CC labels and Openverse edge cases.
        let mut commons = hit("commons.wikimedia.org");
        commons
            .metadata
            .insert("license".into(), "CC BY-SA 4.0".into());
        assert_eq!(license_label(&commons), "CC-BY-SA-4.0");
        commons.metadata.insert("license".into(), "CC0 1.0".into());
        assert_eq!(license_label(&commons), "CC0-1.0");

        let mut openverse = hit("openverse.org");
        openverse.metadata.insert("license".into(), "BY-SA".into());
        openverse
            .metadata
            .insert("license_version".into(), "   ".into());
        assert_eq!(license_label(&openverse), "CC-BY-SA");

        for sentinel in ["noassertion", "none", "NOASSERTION", "NONE"] {
            let mut item = hit("example.org");
            item.metadata.insert("license".into(), sentinel.into());
            assert!(license_label(&item).is_empty());
        }
    }

    #[test]
    fn same_host_license_boost_is_bounded_in_both_directions() {
        let profile = Profile {
            license: "MIT",
            ..Default::default()
        };
        let mut page: Vec<_> = (0..16)
            .map(|i| {
                let mut result = hit("github.com");
                result.title = i.to_string();
                result.url.push_str(&result.title);
                if i >= 7 {
                    result.metadata.insert("license".into(), "MIT".into());
                }
                result
            })
            .collect();
        rerank(profile, History::default(), &mut page);
        assert_eq!(page[5].title, "7");
        for (position, result) in page.iter().enumerate() {
            let before: usize = result.title.parse().unwrap();
            assert!(position.abs_diff(before) <= 2);
            if position >= WINDOW {
                assert_eq!(position, before);
            }
        }
    }

    #[test]
    fn native_and_scalar_rank_math_agree_for_every_window_size() {
        let weights = [
            0.85, 1.0, 1.15, 1.05, 1.0, 1.1, 1.0, 0.85, 1.0, 1.15, 1.0, 1.0,
        ];
        for n in 0..=WINDOW {
            let mut out = [0.0; WINDOW];
            scores(&weights[..n], &mut out[..n]);
            for i in 0..WINDOW {
                let expected = if i < n {
                    weights[i] / (K + f64::from(RANKS[i]))
                } else {
                    0.0
                };
                assert_eq!(out[i].to_bits(), expected.to_bits());
            }
        }
    }
}
