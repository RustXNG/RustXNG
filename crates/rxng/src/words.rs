//! Query word extraction, long-query detection, key-term shortening, and stem overlap.

use crate::ffi;

pub const LONG_QUERY_WORDS: usize = 8;
const KEY_WORDS: usize = 7;
const KEY_NAMES: usize = 5;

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
    )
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
        let mut items: Vec<String> = Vec::new();
        let mut lower_stems: Vec<String> = Vec::new();
        for raw in query.split(is_sep) {
            let word = raw.trim_matches(['.', '-']);
            if word.len() < 2 {
                continue;
            }
            if word.starts_with("site:") {
                continue;
            }
            let lower = word.to_ascii_lowercase();
            if STOP_WORDS.binary_search(&lower.as_str()).is_ok() {
                continue;
            }
            if items.iter().any(|k| k.eq_ignore_ascii_case(word)) {
                continue;
            }
            let st = stem(&lower).to_owned();
            items.push(word.to_owned());
            lower_stems.push(st);
            if items.len() >= 32 {
                break;
            }
        }
        Self { items, lower_stems }
    }

    pub fn slice(&self) -> &[String] {
        &self.items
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
