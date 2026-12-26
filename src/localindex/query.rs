//! Turns query text into the terms searched on a schema 4 index.

use std::collections::HashSet;

use super::tokenizer::{Runs, Script};
use super::{STOP_WORDS, required_matches};
use crate::query::{CJK_STOP_TERMS, JA_ENDINGS, JA_PARTICLES, KO_PARTICLES, singular};

pub(super) const MAX_QUERY_TERMS: usize = 128;

const RECENT_WORDS: &[&str] = &["latest", "newest", "recent", "recently"];
const RECENT_CJK: &[&str] = &["最新", "新着", "最近", "최신", "최근"];

/// The distinct terms of a query that carry meaning.
///
/// Particles only leave the query, never the index, so cutting one by mistake
/// loosens a match but cannot lose it. A query of nothing but stop words keeps
/// all of them. Singular forms follow the words the query itself contains.
pub(super) fn query_terms(query: &str) -> Result<Vec<String>, String> {
    let mut terms = Terms::default();
    let mut runs = Runs::new(query);
    let mut text = String::new();
    while let Some(run) = runs.next_into(&mut text) {
        if !run.glued {
            terms.end_chunk();
        }
        if run.script.is_cjk() {
            terms.chunk.push_str(&text);
            terms.add_cjk(run.script, &text);
        } else {
            if !STOP_WORDS.contains(&text.as_str()) {
                terms.content.push(&text);
            }
            terms.every.push(&text);
        }
        if terms.content.overflowed {
            break;
        }
    }
    terms.end_chunk();
    if terms.content.words.is_empty() {
        terms.every.finish()
    } else {
        terms.content.finish().map(with_singulars)
    }
}

/// Appends singular forms while they leave the number of required matches as
/// it is, since a page may contain only the forms the query was written in.
fn with_singulars(mut words: Vec<String>) -> Vec<String> {
    let count = words.len();
    // With one or two words every one is required, so both forms could
    // satisfy the match without the other word.
    if count < 3 {
        return words;
    }
    for index in 0..count {
        if words.len() == MAX_QUERY_TERMS
            || required_matches(words.len() + 1) > required_matches(count)
        {
            break;
        }
        if let Some(form) = singular(&words[index])
            && !words.contains(&form)
        {
            words.push(form);
        }
    }
    words
}

/// Whether the query itself asks for recent pages.
pub(super) fn wants_recent(query: &str) -> bool {
    let mut runs = Runs::new(query);
    let mut text = String::new();
    while let Some(run) = runs.next_into(&mut text) {
        let recent = if run.script.is_cjk() {
            RECENT_CJK.iter().any(|word| text.contains(word))
        } else {
            RECENT_WORDS.contains(&text.as_str())
        };
        if recent {
            return true;
        }
    }
    false
}

/// The bigrams of a CJK term in order, as the index tokenizer emits them.
pub(super) fn bigrams(term: &str) -> Vec<String> {
    let chars: Vec<char> = term.chars().collect();
    chars.windows(2).map(|pair| pair.iter().collect()).collect()
}

/// Estimates how many words an unsegmented CJK term consists of.
pub(super) fn word_count(term: &str) -> usize {
    let mut runs = Runs::new(term);
    let mut text = String::new();
    let mut words = 0;
    while let Some(run) = runs.next_into(&mut text) {
        words += match run.script {
            Script::Han => text.chars().count().div_ceil(2),
            // Hiragana next to other scripts is mostly inflection.
            Script::Hiragana => 0,
            Script::Katakana | Script::Hangul | Script::Spaced => 1,
        };
    }
    words.max(1)
}

#[derive(Default)]
struct Terms {
    content: OrderedTerms,
    every: OrderedTerms,
    /// CJK text since the last separator.
    chunk: String,
    /// CJK text since the last separator or particle.
    piece: String,
}

impl Terms {
    fn add_cjk(&mut self, script: Script, text: &str) {
        match script {
            Script::Hiragana if JA_PARTICLES.contains(&text) => self.end_piece(),
            Script::Hiragana if !self.piece.is_empty() => {
                // Re-check stripped stems so chained particles like については do not glue onto nouns.
                let stem = JA_ENDINGS
                    .iter()
                    .find_map(|ending| text.strip_suffix(ending));
                if let Some(stem) = stem {
                    if stem.is_empty() || JA_PARTICLES.contains(&stem) {
                        self.end_piece();
                    } else {
                        self.piece.push_str(stem);
                        self.end_piece();
                    }
                } else {
                    self.piece.push_str(text);
                }
            }
            Script::Hangul if KO_PARTICLES.contains(&text) || CJK_STOP_TERMS.contains(&text) => {
                self.end_piece();
            }
            Script::Hangul => {
                // One remaining syllable is more likely part of the word.
                let stem = KO_PARTICLES
                    .iter()
                    .filter_map(|particle| text.strip_suffix(particle))
                    .find(|stem| stem.chars().count() >= 2);
                self.piece.push_str(stem.unwrap_or(text));
                if stem.is_some() {
                    self.end_piece();
                }
            }
            _ => self.piece.push_str(text),
        }
    }

    fn end_piece(&mut self) {
        if !self.piece.is_empty() && !CJK_STOP_TERMS.contains(&self.piece.as_str()) {
            self.content.push(&self.piece);
        }
        self.piece.clear();
    }

    fn end_chunk(&mut self) {
        self.end_piece();
        if !self.chunk.is_empty() {
            self.every.push(&self.chunk);
            self.chunk.clear();
        }
    }
}

#[derive(Default)]
struct OrderedTerms {
    words: Vec<String>,
    seen: HashSet<String>,
    overflowed: bool,
}

impl OrderedTerms {
    fn push(&mut self, term: &str) {
        if !self.overflowed && !self.seen.contains(term) {
            if self.words.len() == MAX_QUERY_TERMS {
                self.overflowed = true;
                return;
            }
            self.seen.insert(term.to_owned());
            self.words.push(term.to_owned());
        }
    }

    fn finish(self) -> Result<Vec<String>, String> {
        if self.overflowed {
            return Err("local search query has too many terms".to_string());
        }
        Ok(self.words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn particles_separate_japanese_terms() {
        for (query, expected) in [
            ("Rustの所有権", &["rust", "所有権"][..]),
            ("所有権と借用の違いは何ですか", &["所有権", "借用", "違い"]),
            ("資料については確認する", &["資料", "確認"]),
            ("Rustの使い方を教えてください", &["rust", "使い方"]),
            ("読み込みを高速化する", &["読み込み", "高速化"]),
            ("ひらがな", &["ひらがな"]),
            ("ﾒﾓﾘ管理", &["メモリ管理"]),
        ] {
            assert_eq!(query_terms(query).unwrap(), expected, "{query}");
        }
    }

    #[test]
    fn korean_words_lose_their_particles() {
        assert_eq!(
            query_terms("러스트의 소유권은 무엇인가").unwrap(),
            ["러스트", "소유권"]
        );
        assert_eq!(query_terms("Rust의 속도").unwrap(), ["rust", "속도"]);
    }

    #[test]
    fn singular_forms_never_raise_the_number_of_required_matches() {
        assert_eq!(
            query_terms("rust async traits explained").unwrap(),
            ["rust", "async", "traits", "explained", "trait"]
        );
        for query in [
            "generics",
            "python generics",
            "rust vectors slices",
            "kubernetes pods pandas status",
            "one two three four five queries",
            "caches queries classes boxes indexes branches tables",
        ] {
            let words = query.split_whitespace().count();
            let terms = query_terms(query).unwrap();
            assert_eq!(terms[..words].join(" "), query);
            assert_eq!(required_matches(terms.len()), required_matches(words));
        }
        assert_eq!(query_terms("python generics").unwrap().len(), 2);
    }

    #[test]
    fn queries_of_only_stop_words_keep_them() {
        assert_eq!(query_terms("The Who").unwrap(), ["the", "who"]);
        assert_eq!(query_terms("とは").unwrap(), ["とは"]);
        assert_eq!(query_terms("왜").unwrap(), ["왜"]);
    }

    #[test]
    fn compounds_count_as_several_words() {
        for (term, words) in [
            ("所有権", 2),
            ("メモリ管理", 2),
            ("デッドロック", 1),
            ("読み込み", 2),
            ("ひらがな", 1),
            ("검색엔진", 1),
        ] {
            assert_eq!(word_count(term), words, "{term}");
        }
    }

    #[test]
    fn recency_words_are_recognised_in_every_language() {
        for query in ["latest rust release", "Rustの最新情報", "최신 러스트"] {
            assert!(wants_recent(query), "{query}");
        }
        assert!(!wants_recent("rust release notes"));
    }
}
