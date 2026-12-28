//! Query word extraction, long-query detection, key-term shortening, and stem overlap.

use crate::ffi;

pub const LONG_QUERY_WORDS: usize = 8;
const KEY_WORDS: usize = 7;
const KEY_NAMES: usize = 5;
const MAX_WORDS: usize = 32;
const MAX_KANJI_SUB_CHUNKS: usize = 12;
const MAX_KANJI_BIGRAMS: usize = 8;

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "between", "by", "did", "do", "does", "for",
    "from", "how", "in", "into", "is", "it", "its", "my", "no", "non", "not", "of", "on", "or",
    "our", "than", "that", "the", "their", "then", "these", "this", "to", "use", "used", "using",
    "versus", "via", "vs", "was", "were", "what", "which", "why", "with", "without", "your",
];

#[derive(Debug, Clone, Default)]
pub struct Words {
    items: Vec<String>,
    lower_stems: Vec<String>,
    base_terms: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScriptClass {
    AsciiAlnum,
    Hiragana,
    Katakana,
    Kanji,
    Other,
}

fn is_sep(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t'
            | '\r'
            | '\n'
            | ','
            | ';'
            | ':'
            | '/'
            | '('
            | ')'
            | '['
            | ']'
            | '"'
            | '\''
            | '!'
            | '?'
            | '\u{3000}'
            | '\u{3001}'
            | '\u{3002}'
            | '\u{30FB}'
            | '\u{300C}'
            | '\u{300D}'
            | '\u{300E}'
            | '\u{300F}'
            | '\u{3010}'
            | '\u{3011}'
            | '\u{FF08}'
            | '\u{FF09}'
            | '\u{FF01}'
            | '\u{FF1F}'
    )
}

fn is_kanji(c: char) -> bool {
    let cp = c as u32;
    (0x4E00..=0x9FFF).contains(&cp) || cp == 0x3005
}

fn is_hiragana(c: char) -> bool {
    (0x3040..=0x309F).contains(&(c as u32))
}

fn is_katakana(c: char) -> bool {
    let cp = c as u32;
    (0x30A0..=0x30FF).contains(&cp) || (0xFF66..=0xFF9D).contains(&cp)
}

fn script_class(c: char) -> ScriptClass {
    if c.is_ascii_alphanumeric() {
        ScriptClass::AsciiAlnum
    } else if is_hiragana(c) {
        ScriptClass::Hiragana
    } else if is_katakana(c) {
        ScriptClass::Katakana
    } else if is_kanji(c) {
        ScriptClass::Kanji
    } else {
        ScriptClass::Other
    }
}

fn is_hiragana_particle(s: &str) -> bool {
    matches!(
        s,
        "の" | "は" | "が" | "を" | "に" | "で" | "と" | "も" | "へ" | "や"
    )
}

fn split_script_segments(raw: &str) -> Vec<(&str, ScriptClass, bool)> {
    if raw.is_ascii() {
        let trimmed = raw.trim_matches(['.', '-']);
        return if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![(trimmed, ScriptClass::AsciiAlnum, true)]
        };
    }
    let mut out = Vec::new();
    let mut cur_start: Option<usize> = None;
    let mut cur_class = ScriptClass::Other;

    for (idx, ch) in raw.char_indices() {
        let cls = if cur_class == ScriptClass::AsciiAlnum
            && cur_start.is_some()
            && matches!(ch, '+' | '#' | '.' | '-' | '_')
        {
            ScriptClass::AsciiAlnum
        } else {
            script_class(ch)
        };
        if cls == ScriptClass::Other {
            if let Some(s) = cur_start.take() {
                let seg = raw[s..idx].trim_matches(['.', '-']);
                if !seg.is_empty() {
                    out.push((seg, cur_class, false));
                }
            }
            continue;
        }
        match cur_start {
            Some(s) if cur_class != cls => {
                let seg = raw[s..idx].trim_matches(['.', '-']);
                if !seg.is_empty() {
                    out.push((seg, cur_class, false));
                }
                cur_start = Some(idx);
                cur_class = cls;
            }
            None => {
                cur_start = Some(idx);
                cur_class = cls;
            }
            _ => {}
        }
    }
    if let Some(s) = cur_start {
        let seg = raw[s..].trim_matches(['.', '-']);
        if !seg.is_empty() {
            out.push((seg, cur_class, false));
        }
    }
    if out.len() == 1 {
        out[0].2 = true;
    }
    out
}

fn sampled_window_indices(total: usize, cap: usize) -> Vec<usize> {
    if total <= cap {
        return (0..total).collect();
    }
    if cap <= 1 {
        return if cap == 1 { vec![0] } else { Vec::new() };
    }
    let mut idxs = Vec::with_capacity(cap);
    for k in 0..cap {
        let pos = k * (total - 1) / (cap - 1);
        if idxs.last().copied() != Some(pos) {
            idxs.push(pos);
        }
    }
    idxs
}

fn push_kanji_subchunks(
    kanji: &str,
    items: &mut Vec<String>,
    lower_stems: &mut Vec<String>,
) {
    let mut offsets: Vec<usize> = kanji.char_indices().map(|(i, _)| i).collect();
    let char_len = offsets.len();
    if char_len < 6 {
        return;
    }
    offsets.push(kanji.len());

    let mut emitted = 0usize;
    let bigram_total = char_len - 1;
    let bigram_cap = MAX_KANJI_BIGRAMS.min(MAX_KANJI_SUB_CHUNKS);
    for start_c in sampled_window_indices(bigram_total, bigram_cap) {
        if items.len() >= MAX_WORDS || emitted >= MAX_KANJI_SUB_CHUNKS {
            break;
        }
        let sub = &kanji[offsets[start_c]..offsets[start_c + 2]];
        if !items.iter().any(|k| k == sub) {
            items.push(sub.to_owned());
            lower_stems.push(sub.to_owned());
            emitted += 1;
        }
    }

    let trigram_total = char_len - 2;
    let trigram_cap = MAX_KANJI_SUB_CHUNKS.saturating_sub(emitted);
    for start_c in sampled_window_indices(trigram_total, trigram_cap) {
        if items.len() >= MAX_WORDS || emitted >= MAX_KANJI_SUB_CHUNKS {
            break;
        }
        let sub = &kanji[offsets[start_c]..offsets[start_c + 3]];
        if !items.iter().any(|k| k == sub) {
            items.push(sub.to_owned());
            lower_stems.push(sub.to_owned());
            emitted += 1;
        }
    }
}

fn stem(word: &str) -> &str {
    if !word.is_ascii() {
        return word;
    }
    for suffix in ["ations", "ation", "ings", "ing", "ies", "ed", "es", "s"] {
        if word.len() >= suffix.len() + 4 && word[word.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        {
            return &word[..word.len() - suffix.len()];
        }
    }
    word
}

fn is_name(word: &str, index: usize) -> bool {
    let b = word.as_bytes();
    if b.is_empty() {
        return false;
    }
    if index > 0 && b[0].is_ascii_uppercase() {
        return true;
    }
    if b[1..].iter().any(u8::is_ascii_uppercase) {
        return true;
    }
    let is_year = b.len() == 4
        && (b.starts_with(b"19") || b.starts_with(b"20"))
        && b.iter().all(u8::is_ascii_digit);
    !is_year && b.iter().any(u8::is_ascii_digit)
}

impl Words {
    pub fn of(query: &str) -> Self {
        let mut raw_tokens: Vec<(&str, ScriptClass, bool)> = Vec::new();
        for raw in query.split(is_sep) {
            let trimmed = raw.trim_matches(['.', '-']);
            if trimmed.is_empty() || trimmed.starts_with("site:") {
                continue;
            }
            raw_tokens.extend(split_script_segments(trimmed));
        }

        let has_meaningful = raw_tokens.iter().any(|(seg, cls, standalone)| match cls {
            ScriptClass::AsciiAlnum => {
                seg.len() >= 2
                    && STOP_WORDS
                        .binary_search(&seg.to_ascii_lowercase().as_str())
                        .is_err()
            }
            ScriptClass::Kanji => seg.chars().count() >= 2 || *standalone,
            ScriptClass::Katakana | ScriptClass::Hiragana => seg.chars().count() >= 2,
            ScriptClass::Other => false,
        });

        let mut items: Vec<String> = Vec::new();
        let mut lower_stems: Vec<String> = Vec::new();
        let mut base_terms: Vec<String> = Vec::new();

        for (seg, cls, standalone) in raw_tokens {
            if items.len() >= MAX_WORDS {
                break;
            }
            if seg.starts_with("site:") {
                continue;
            }
            if cls == ScriptClass::AsciiAlnum {
                if seg.len() < 2 {
                    continue;
                }
                let lower = seg.to_ascii_lowercase();
                if STOP_WORDS.binary_search(&lower.as_str()).is_ok() {
                    continue;
                }
                if items.iter().any(|k| k.eq_ignore_ascii_case(seg)) {
                    continue;
                }
                let st = stem(&lower).to_owned();
                items.push(seg.to_owned());
                lower_stems.push(st);
                base_terms.push(lower);
                continue;
            }

            let c_len = seg.chars().count();
            if has_meaningful {
                match cls {
                    ScriptClass::Hiragana => {
                        if c_len < 2 || is_hiragana_particle(seg) {
                            continue;
                        }
                    }
                    ScriptClass::Katakana => {
                        if c_len < 2 {
                            continue;
                        }
                    }
                    ScriptClass::Kanji => {
                        if c_len < 2 && !standalone {
                            continue;
                        }
                    }
                    ScriptClass::AsciiAlnum | ScriptClass::Other => continue,
                }
            } else if c_len == 0 {
                continue;
            }

            if !items.iter().any(|k| k == seg) {
                items.push(seg.to_owned());
                lower_stems.push(seg.to_owned());
                base_terms.push(seg.to_owned());
            }
            if cls == ScriptClass::Kanji && c_len >= 6 {
                push_kanji_subchunks(seg, &mut items, &mut lower_stems);
            }
        }

        Self {
            items,
            lower_stems,
            base_terms,
        }
    }

    pub fn slice(&self) -> &[String] {
        &self.items
    }

    pub fn base_terms(&self) -> &[String] {
        &self.base_terms
    }

    pub fn is_long(&self) -> bool {
        if self.items.len() < LONG_QUERY_WORDS {
            return false;
        }
        self.items.iter().all(|w| w.is_ascii())
    }

    /// Fraction of meaningful query stems present in `parts` (uses AVX2 `memmem_ci`).
    pub fn share(&self, parts: &[&str]) -> f64 {
        if self.lower_stems.is_empty() {
            return 1.0;
        }
        let mut found = 0usize;
        for st in &self.lower_stems {
            let needle = st.as_bytes();
            if parts.iter().any(|p| ffi::memmem_ci(p.as_bytes(), needle).is_some()) {
                found += 1;
            }
        }
        found as f64 / self.lower_stems.len() as f64
    }

    /// Shortens a long query to up to 7 words, prioritizing proper nouns/numbers/versions.
    pub fn key_query(&self) -> String {
        let n = self.items.len();
        let mut keep = vec![false; n];
        let mut count = 0usize;
        for (i, w) in self.items.iter().enumerate() {
            if count < KEY_NAMES && is_name(w, i) {
                keep[i] = true;
                count += 1;
            }
        }
        for (i, k) in keep.iter_mut().enumerate() {
            if count >= KEY_WORDS {
                break;
            }
            if !*k && i < n {
                *k = true;
                count += 1;
            }
        }
        let mut out = String::new();
        for (i, w) in self.items.iter().enumerate() {
            if keep[i] {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(w);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_words_are_strictly_sorted() {
        for pair in STOP_WORDS.windows(2) {
            assert!(pair[0] < pair[1], "STOP_WORDS out of order: {:?}", pair);
        }
    }

    #[test]
    fn cjk_script_transition_splits_and_drops_particles() {
        let w = Words::of("Rustのエラー処理");
        assert_eq!(w.slice(), &["Rust", "エラー", "処理"]);
        assert!(!w.is_long());

        let w2 = Words::of("Pythonの使い方");
        assert_eq!(w2.slice(), &["Python"]);

        let w3 = Words::of("犬 の 種類");
        assert_eq!(w3.slice(), &["犬", "種類"]);
    }

    #[test]
    fn long_kanji_compound_emits_bounded_subchunks() {
        let w = Words::of("年末調整扶養控除");
        assert!(!w.is_long());
        assert_eq!(w.slice()[0], "年末調整扶養控除");
        assert!(w.slice().iter().any(|t| t == "年末"));
        assert!(w.slice().iter().any(|t| t == "調整"));
        assert!(w.slice().iter().any(|t| t == "扶養"));
        assert!(w.slice().iter().any(|t| t == "控除"));
        assert!(w.slice().len() <= 13);
        assert_eq!(w.base_terms(), &["年末調整扶養控除"]);

        let w2 = Words::of("高額療養費制度");
        assert!(w2.slice().iter().any(|t| t == "高額"));
        assert!(w2.slice().iter().any(|t| t == "療養費"));
        assert!(w2.slice().iter().any(|t| t == "制度"));
        assert!(w2.share(&["高額療養費の支給について"]) > 0.2);
    }

    #[test]
    fn particles_only_query_retains_fallback_token() {
        let w = Words::of("の");
        assert_eq!(w.slice(), &["の"]);
    }
}
