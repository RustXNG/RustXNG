//! Official documentation pages by title, from a catalog built into the binary.
//!
//! Free search APIs find a project's home page but rarely the page the query
//! asks for. The catalog lists URLs and titles that projects publish in Sphinx
//! inventories, sitemaps and contents pages (`tools/build_doc_catalog.py`).
//! Only queries that name a cataloged project, or an API identifier that a
//! single project documents, are answered.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{self, BufRead, BufReader, Write};
use std::sync::{Arc, LazyLock, OnceLock};

use crate::engine::util::ResultBuilder;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::settings::EngineConfig;

// engine-id: doc_catalog

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general", "it"],
    shortcut: "docs",
    paging: false,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 2.0,
};

const CATALOG: &[u8] = include_bytes!("../../data/doc-catalog.tsv.gz");
const MAX_RESULTS: usize = 5;
/// Candidates decoded for URL-based rescoring before the final cut.
const POOL: usize = 3 * MAX_RESULTS;
/// Share of a score taken from pages under `/faq/` or `/c-api/` nobody asked for.
const OFF_TOPIC_PENALTY: f64 = 0.45;
/// Share of a score taken from `/glossary/` pages unless a definition was asked for.
const GLOSSARY_PENALTY: f64 = 0.25;
/// Share of a score added to `/tutorial/` and `/guide/` pages for beginner queries.
const TUTORIAL_LIFT: f64 = 0.3;
/// Words that name a thing a page documents rather than the page itself.
const SOFT_TERMS: &[&[u8]] = &[b"method"];
/// Words asking for a beginner path through the documentation.
const TUTORIAL_WORDS: &[&str] = &[
    "tutorial",
    "getting started",
    "チュートリアル",
    "入門",
    "튜토리얼",
    "입문",
];
/// Words asking for FAQ or C-API pages by name.
const OFF_TOPIC_WORDS: &[&str] = &[
    "faq",
    "c-api",
    "c api",
    "capi",
    "cpython",
    "unittest",
    "よくある質問",
    "자주",
];
/// Words asking for glossary or definition pages by name.
const GLOSSARY_WORDS: &[&str] = &["glossary", "definition", "用語", "意味", "とは"];
/// Smallest share of the query's information a page must cover.
const MIN_COVERAGE: f64 = 0.5;
/// Relaxed coverage floor for long CJK prose queries with untranslated bigrams.
const CJK_PROSE_MIN_COVERAGE: f64 = 0.30;
/// Minimum IDF weight for a single title hit to qualify under `CJK_PROSE_MIN_COVERAGE`.
const HIGH_IDF_WEIGHT: f64 = 3.5;
/// Weight of a match in the documented names against one in the title.
const KEYWORD_WEIGHT: f64 = 0.6;

/// Words that ask for documentation in general, not for a particular page.
const GENERIC: &[&str] = &[
    "a",
    "an",
    "and",
    "api",
    "command",
    "doc",
    "documentation",
    "example",
    "for",
    "guide",
    "how",
    "in",
    "is",
    "manual",
    "of",
    "official",
    "on",
    "or",
    "page",
    "reference",
    "site",
    "the",
    "to",
    "tutorial",
    "use",
    "using",
    "website",
    "what",
    "with",
];
/// ASCII words that ask for a project's documentation (whole tokens only).
const DOCUMENTATION_ASCII: &[&str] = &["doc", "documentation", "manual", "tutorial"];
/// CJK words that ask for a project's documentation (substring match).
const DOCUMENTATION_CJK: &[&str] = &[
    "ドキュメント",
    "リファレンス",
    "マニュアル",
    "入門",
    "日本語",
    "チュートリアル",
    "문서",
    "입문",
    "튜토리얼",
];
const GENERIC_CJK: &[&str] = &[
    "公式",
    "ドキュメント",
    "リファレンス",
    "マニュアル",
    "使い方",
    "入門",
    "日本語",
    "とは",
    "サイト",
    "ガイド",
    "方法",
    "一覧",
    "書き方",
    "参照",
    "手順",
    "概要",
    "基本",
    "解説",
    "공식",
    "가이드",
    "입문",
    "레퍼런스",
    "참조",
    "설명",
    "사용법",
    "기본",
    "개요",
    "목록",
    "한국어",
    "방법",
    "문서",
];

// Catalog-specific vocabulary supplements the shared ranking concepts.
const CJK_TERMS: &[(&str, &[&str])] = &[
    ("ごみ", &["garbage", "cleanup"]),
    ("アクセス", &["access"]),
    ("アニメーション", &["animation", "animate"]),
    ("イテレータ", &["iterator"]),
    ("イベント", &["event"]),
    ("イメージ", &["image"]),
    ("インデックス", &["indexing"]),
    ("インライン", &["inline", "display"]),
    ("エラー", &["error"]),
    ("エージェント", &["agent"]),
    ("カラム", &["column"]),
    ("カーネル", &["kernel"]),
    ("ガバナンス", &["governance"]),
    ("キット", &["kit"]),
    ("キャッシュ", &["cache", "caching"]),
    ("キーフレーム", &["keyframe", "animation"]),
    ("クエリ", &["query"]),
    ("クラス", &["class"]),
    ("クラスタ", &["cluster"]),
    ("クロージャ", &["closure"]),
    ("コピー", &["copy", "copie", "clone"]),
    ("コマンドライン", &["command", "line", "cli", "argument"]),
    ("コミット", &["commit"]),
    ("コンパイラ", &["compiler"]),
    ("コンパイル", &["compile", "compiler"]),
    ("サンドボックス", &["sandbox", "sandboxe"]),
    ("サーバー", &["server"]),
    ("シャドウ", &["shadow"]),
    ("スキーマ", &["schema"]),
    ("スクロール", &["scroll", "view"]),
    ("スタイルシート", &["stylesheet", "xslt", "css"]),
    ("ストレージ", &["storage"]),
    ("スレッド", &["thread"]),
    ("ゼロ", &["zero", "nonzero"]),
    ("ソート", &["sort"]),
    ("タグ", &["tag"]),
    ("タスク", &["task", "future", "asyncio"]),
    ("チュートリアル", &["tutorial"]),
    ("テスト", &["test", "testing"]),
    ("テーブル", &["table"]),
    ("ディレクティブ", &["directive"]),
    ("デスクトップ", &["desktop"]),
    ("デバッガ", &["debugger", "debug", "pdb"]),
    ("デバッグ", &["debug", "debugger", "pdb"]),
    ("トランザクション", &["transaction"]),
    ("ノード", &["node"]),
    ("ハッシュ", &["hash"]),
    ("ハンドブック", &["handbook"]),
    ("バイト列", &["byte"]),
    ("パス", &["path"]),
    ("パッケージ", &["package"]),
    ("パニック", &["panic", "unwind"]),
    ("ビルド", &["build", "builder"]),
    ("ファイル", &["file"]),
    ("ブランチ", &["branch"]),
    ("ブロック", &["block", "display"]),
    ("プロキシ", &["proxy"]),
    ("プロセス", &["process"]),
    ("ボリューム", &["volume"]),
    ("ポインタ", &["pointer"]),
    ("ポート", &["port"]),
    ("マイグレーション", &["migration"]),
    ("マクロ", &["macro"]),
    ("ミドルウェア", &["middleware"]),
    ("メソッド", &["method"]),
    ("メモリ", &["memory"]),
    ("メール", &["email", "mail", "mime"]),
    ("モジュール", &["module"]),
    ("ライフタイム", &["lifetime"]),
    ("ライブラリ", &["library", "crate"]),
    ("ラゲール", &["laguerre"]),
    ("ラベル", &["label"]),
    ("ランタイム", &["runtime"]),
    ("リスト", &["list"]),
    ("リポジトリ", &["repo", "repository"]),
    ("ルーティング", &["routing", "route"]),
    ("ルール", &["policy", "rule"]),
    ("ログ", &["log", "logging"]),
    ("ロック", &["lock"]),
    ("ワークスペース", &["workspace"]),
    ("一部分", &["slice", "substring"]),
    ("並び替え", &["sort"]),
    ("並列", &["concurrency", "parallel"]),
    ("丸み", &["radius", "round"]),
    ("乱数", &["random", "rng"]),
    ("乱数生成器", &["random", "generator", "randomstate"]),
    ("位置", &["position", "geometry"]),
    ("余り", &["remainder", "mod"]),
    ("余弦", &["cosine", "cos"]),
    ("余白", &["margin", "padding", "box"]),
    ("作成", &["create"]),
    ("例外", &["exception"]),
    ("倍精度", &["f64", "binary64", "double"]),
    ("停止", &["shutdown", "stop"]),
    ("入れ替え", &["rotate", "rotation"]),
    ("全文検索", &["textsearch", "search"]),
    ("共有", &["share", "shared", "sync"]),
    ("出力", &["output", "export", "generate"]),
    ("分割", &["split"]),
    ("切り出", &["slice", "view"]),
    ("列挙型", &["enum"]),
    ("利用者", &["user"]),
    ("制限", &["limit", "restrict"]),
    ("削除", &["delete", "drop", "remove", "clear"]),
    ("割り算", &["division", "divide", "div"]),
    ("匿名", &["anonymous", "do"]),
    ("十進数字", &["decimal", "isdecimal"]),
    ("単体", &["unit"]),
    ("単精度", &["f32", "binary32", "single"]),
    ("印", &["marker", "trait"]),
    ("参照", &["reference", "ref", "borrow"]),
    ("反復子", &["iterator"]),
    ("取り消し", &["cancel", "cancelled", "cancellederror"]),
    ("取得", &["get", "fetch"]),
    ("受信", &["receive", "input"]),
    ("古い", &["old", "stale"]),
    ("同期", &["sync", "synchronous"]),
    ("向き", &["dir", "direction"]),
    ("呼び出", &["call", "invoke"]),
    ("商", &["quotient"]),
    ("四角形", &["rect", "rectangle"]),
    ("図形", &["shape", "svg"]),
    ("型", &["type"]),
    ("型ヒント", &["type"]),
    ("変換", &["transform", "convert", "xslt", "generate"]),
    ("変数", &["variable"]),
    ("変更", &["alter", "modify", "update"]),
    ("変更不可", &["immutable", "interior"]),
    ("多項式", &["polynomial", "poly", "poly1d"]),
    ("安全", &["safe", "safety"]),
    ("定数", &["constant", "const"]),
    ("定義", &["define", "definition"]),
    ("実行", &["execute", "run", "exec"]),
    ("対話", &["interactive"]),
    ("導入", &["install", "setup"]),
    ("属性", &["attribute"]),
    ("差", &["difference", "diff"]),
    ("引数", &["argument", "arg"]),
    ("役割", &["role"]),
    ("待って", &["wait", "graceful"]),
    ("待つ", &["wait", "graceful"]),
    ("従来", &["legacy", "classic"]),
    ("復元", &["restore", "restored"]),
    ("所有権", &["ownership", "owner"]),
    ("手作業", &["manual"]),
    ("手続き", &["procedure"]),
    ("拡張機能", &["extension"]),
    ("接続", &["connection", "network", "context"]),
    ("描画", &["render", "paint", "reveal"]),
    ("整数", &["integer", "int"]),
    ("文字", &["text", "string", "char"]),
    ("文字列", &["string"]),
    ("文字配列", &["char", "chararray", "string"]),
    ("方向", &["dir", "direction"]),
    ("日付", &["date", "datetime"]),
    ("日時", &["time", "date"]),
    ("時刻", &["time", "date"]),
    ("時間切れ", &["timeout", "timeouterror"]),
    ("暗号", &["crypto", "encrypt"]),
    ("更新", &["update"]),
    ("書き換え", &["mutable", "mutability", "mutate", "modify"]),
    ("最小二乗", &["least", "square", "fit", "lstsq"]),
    ("枠線", &["border", "box"]),
    ("検査", &["test", "testing"]),
    ("検索", &["search"]),
    ("構築", &["setup", "build", "bootstrap"]),
    ("構造体", &["struct"]),
    ("権限", &["permission", "policy", "access"]),
    ("止め", &["stop", "shutdown"]),
    ("正弦", &["sine", "sin"]),
    ("正接", &["tangent", "tan"]),
    ("比較", &["compare", "diff"]),
    ("浮動小数点", &["float", "floating", "f32", "f64"]),
    ("消える", &["clear", "prune", "gc"]),
    ("消す", &["clear", "prune", "gc"]),
    ("清掃", &["garbage", "cleanup"]),
    ("状態", &["state", "status"]),
    ("理由", &["reason", "detail"]),
    ("環境変数", &["env"]),
    ("画面", &["page", "screen"]),
    ("番号", &["number", "numbering"]),
    ("省略可能", &["optional", "partial", "utility"]),
    ("確認", &["check", "verify"]),
    ("符号なし", &["unsigned", "u8", "u16", "u32", "u64"]),
    ("符号付き", &["signed", "i8", "i16", "i32", "i64"]),
    ("箇条書き", &["list", "marker"]),
    ("索引", &["indexing", "index"]),
    ("終了", &["shutdown", "stop"]),
    ("組み込み型", &["utility", "builtin"]),
    ("組織", &["org", "organization"]),
    ("結合", &["join", "merge", "concat"]),
    ("統合", &["integration"]),
    ("繰り返し", &["iterator", "iter", "loop"]),
    ("脆弱性", &["vulnerability", "scout", "cve"]),
    ("自動", &["auto", "automatic"]),
    ("表示", &["show", "display"]),
    ("複製", &["copy", "copie", "clone", "duplicate"]),
    ("要素", &["element"]),
    ("規則", &["policy", "rule"]),
    ("親", &["parent", "root", "node"]),
    ("解放", &["drop", "free", "release"]),
    ("言語モデル", &["model", "llm"]),
    ("記号", &["marker", "symbol"]),
    ("設定", &["config"]),
    ("許可", &["permission", "policy", "access"]),
    ("証明書", &["certificate", "tls"]),
    ("認証", &["auth", "authentication"]),
    ("認証局", &["ca", "authority"]),
    ("辞書", &["dictionarie"]),
    ("送信", &["send", "output"]),
    ("通信", &["connection", "network", "context"]),
    ("通知", &["notification"]),
    ("連結", &["chain", "join", "concat"]),
    ("違い", &["diff", "compare"]),
    ("遷移", &["transition", "reveal"]),
    ("配列", &["array"]),
    ("配置", &["deploy"]),
    ("開始", &["start", "create", "run"]),
    ("関数", &["function"]),
    ("集合", &["set"]),
    ("電子証明書", &["certificate", "tls"]),
    ("非同期", &["async", "asyncio", "asynchronous"]),
    ("非同期処理", &["async", "promise"]),
    ("검색", &["search"]),
    ("검증", &["check", "verify"]),
    ("구조체", &["struct"]),
    ("권한", &["permission", "policy", "access"]),
    ("규칙", &["policy", "rule"]),
    ("날짜", &["date", "datetime"]),
    ("노드", &["node"]),
    ("딕셔너리", &["dictionarie"]),
    ("라벨", &["label"]),
    ("라우팅", &["routing", "route"]),
    ("라이프타임", &["lifetime"]),
    ("러스트", &["rust"]),
    ("런타임", &["runtime"]),
    ("로그", &["log", "logging"]),
    ("로킹", &["lock"]),
    ("리스트", &["list"]),
    ("마이그레이션", &["migration"]),
    ("만들기", &["create"]),
    ("매크로", &["macro"]),
    ("메모리", &["memory"]),
    ("메서드", &["method"]),
    ("모듈", &["module"]),
    ("문자열", &["string"]),
    ("미들웨어", &["middleware"]),
    ("방향", &["dir", "direction"]),
    ("변경", &["alter", "modify", "update"]),
    ("병렬", &["concurrency", "parallel"]),
    ("볼륨", &["volume"]),
    ("비교", &["compare", "diff"]),
    ("비동기처리", &["async", "promise"]),
    ("빌드", &["build", "builder"]),
    ("삭제", &["delete", "drop", "remove", "clear"]),
    ("상태", &["state", "status"]),
    ("생성", &["create"]),
    ("서버", &["server"]),
    ("설정", &["config"]),
    ("속성", &["attribute"]),
    ("수신", &["receive", "input"]),
    ("스레드", &["thread"]),
    ("스키마", &["schema"]),
    ("스토리지", &["storage"]),
    ("시간", &["time", "date"]),
    ("알림", &["notification"]),
    ("암호화", &["crypto", "encrypt"]),
    ("압축", &["compress"]),
    ("업데이트", &["update"]),
    ("역할", &["role"]),
    ("연결", &["connection", "network", "context"]),
    ("열거형", &["enum"]),
    ("예외", &["exception"]),
    ("오류", &["error"]),
    ("요소", &["element"]),
    ("이미지", &["image"]),
    ("이벤트", &["event"]),
    ("인덱스", &["indexing"]),
    ("인덱싱", &["indexing", "index"]),
    ("인증", &["auth", "authentication"]),
    ("인증서", &["certificate", "tls"]),
    ("잠금", &["lock"]),
    ("전송", &["send", "output"]),
    ("정규식", &["regex"]),
    ("정렬", &["sort"]),
    ("제한", &["limit", "restrict"]),
    ("종료", &["shutdown", "stop"]),
    ("지시어", &["directive"]),
    ("집합", &["set"]),
    ("캐시", &["cache", "caching"]),
    ("커널", &["kernel"]),
    ("커밋", &["commit"]),
    ("컬럼", &["column"]),
    ("컴파일", &["compile", "compiler"]),
    ("컴파일러", &["compiler"]),
    ("쿼리", &["query"]),
    ("클래스", &["class"]),
    ("클러스터", &["cluster"]),
    ("클로저", &["closure"]),
    ("타입", &["type"]),
    ("타입힌트", &["typing", "type"]),
    ("태그", &["tag"]),
    ("테스트", &["test", "testing"]),
    ("테이블", &["table"]),
    ("트랜잭션", &["transaction"]),
    ("파일", &["file"]),
    ("패키지", &["package"]),
    ("포인터", &["pointer"]),
    ("포트", &["port"]),
    ("프록시", &["proxy"]),
    ("함수", &["function"]),
    ("해시", &["hash"]),
    ("핸드북", &["handbook"]),
    ("환경변수", &["env"]),
];

/// Camel-case brand names that are not API identifiers.
const BRAND_WORDS: &[&str] = &[
    "chatgpt",
    "devops",
    "github",
    "gitlab",
    "graphql",
    "javascript",
    "linkedin",
    "macos",
    "mongodb",
    "openai",
    "postgresql",
    "powershell",
    "typescript",
    "wordpress",
    "youtube",
];
/// Project names too generic to claim the head of a dotted identifier.
const GENERIC_HEADS: &[&str] = &["classic", "core", "learn", "registry", "router", "secure"];
/// Dotted suffixes that make a word a file or host name, not an identifier.
const FILE_SUFFIXES: &[&str] = &[
    "ai", "app", "c", "cfg", "cn", "com", "conf", "cpp", "css", "dev", "edu", "exe", "go", "gov",
    "h", "html", "ini", "io", "java", "jp", "jpg", "js", "json", "kr", "lock", "log", "md", "net",
    "org", "pdf", "png", "py", "rb", "rs", "sh", "so", "svg", "toml", "ts", "txt", "uk", "xml",
    "yaml", "yml", "zip",
];
/// Fast non-cryptographic hasher for internal integer and short byte keys.
#[derive(Default)]
struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline(always)]
    fn add(&mut self, value: u64) {
        self.hash = (self.hash.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FxHasher {
    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        let mut at = 0;
        while at + 8 <= bytes.len() {
            let chunk = u64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap());
            self.add(chunk);
            at += 8;
        }
        let rest = &bytes[at..];
        if !rest.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_ne_bytes(tail));
        }
    }

    #[inline(always)]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    #[inline(always)]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    #[inline(always)]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    #[inline(always)]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    #[inline(always)]
    fn finish(&self) -> u64 {
        self.hash
    }
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

/// Projects a query selects, and identifiers that selected them unprefixed.
#[derive(Default)]
struct Routed {
    projects: FxHashSet<usize>,
    identifiers: Vec<String>,
}

/// Group id of an identifier that more than one project documents.
const AMBIGUOUS: u16 = u16::MAX;

const BLOCK_ROWS: usize = 16;
const JAPANESE: u8 = 1 << 7;
const HTML: u8 = 1 << 6;
const TOKEN_MASK: u8 = HTML - 1;

#[derive(Debug, PartialEq)]
struct Row {
    url: String,
    title: String,
    project: usize,
}

#[derive(Default)]
struct Project {
    start: u32,
    end: u32,
    group: u16,
    prefix: Box<str>,
    // Distinct URL hosts, in row order, for host-based query routing.
    hosts: Box<[Box<str>]>,
    // Depth, path length and first matching row for each language.
    entries: [Option<(usize, usize, u32)>; 2],
}

#[derive(Default)]
struct Catalog {
    names: FxHashMap<Box<str>, Vec<usize>>,
    /// Comma-separated project names of each group.
    groups: Vec<Box<str>>,
    projects: Vec<Project>,
    terms: Vec<u8>,
    term_starts: Vec<u32>,
    posting_starts: Vec<u32>,
    // Per term: varint deltas of `(row << 1) | in_title`, ascending.
    postings: Box<[u8]>,
    row_flags: Vec<u8>,
    block_row_offsets: Vec<u16>,
    block_starts: Vec<u32>,
    // Zlib blocks of `BLOCK_ROWS` rows, back to back.
    blocks: Box<[u8]>,
    // Sorted identifier hashes and the one group documenting each.
    symbol_hashes: Vec<u32>,
    symbol_groups: Vec<u16>,
}

/// Decodes one term's postings.
struct Postings<'a> {
    bytes: &'a [u8],
    last: u32,
}

impl Iterator for Postings<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        let mut delta = 0;
        let mut shift = 0;
        loop {
            let (&byte, rest) = self.bytes.split_first()?;
            self.bytes = rest;
            delta |= u32::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                break;
            }
            shift += 7;
        }
        self.last += delta;
        Some(self.last)
    }
}

#[cfg(test)]
fn varint_len(value: u32) -> u32 {
    (32 - value.max(1).leading_zeros()).div_ceil(7)
}

/// Writes `value` at `out[at..]` and returns the offset after it.
#[cfg(test)]
fn put_varint(out: &mut [u8], mut at: usize, mut value: u32) -> usize {
    while value >= 0x80 {
        out[at] = value as u8 | 0x80;
        value >>= 7;
        at += 1;
    }
    out[at] = value as u8;
    at + 1
}

/// FNV-1a over the lowercased identifier; modules hash apart from symbols.
#[inline(always)]
fn symbol_hash(module: bool, name: &str) -> u32 {
    let seed = if module { 0x2f0e_9a41 } else { 0x811c_9dc5 };
    name.bytes().fold(seed, |hash, byte| {
        (hash ^ u32::from(byte.to_ascii_lowercase())).wrapping_mul(0x0100_0193)
    })
}

#[inline(always)]
fn is_camel(word: &str) -> bool {
    // A one-letter first hump is a brand ("iPhone", "eBay"), not an identifier.
    let bytes = word.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i - 1].is_ascii_lowercase() && bytes[i].is_ascii_uppercase() {
            return i >= 2;
        }
    }
    false
}

#[inline(always)]
fn is_snake(word: &str) -> bool {
    let bytes = word.as_bytes();
    let mut start = 0;
    while start < bytes.len() && bytes[start] == b'_' {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && bytes[end - 1] == b'_' {
        end -= 1;
    }
    bytes[start..end].contains(&b'_')
}

#[inline(always)]
fn is_identifier_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    let mut at = 1;
    while at < bytes.len() {
        let byte = bytes[at];
        if !(byte.is_ascii_alphanumeric() || byte == b'_') {
            return false;
        }
        at += 1;
    }
    true
}

/// True if every `.`/`::` segment of `a::b.c` is an identifier.
#[inline(always)]
fn is_path_identifier(word: &str) -> bool {
    let bytes = word.as_bytes();
    let mut at = 0;
    let mut segment_start = true;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b':' {
            if at + 1 >= bytes.len() || bytes[at + 1] != b':' || segment_start {
                return false;
            }
            segment_start = true;
            at += 2;
        } else if byte == b'.' {
            if segment_start {
                return false;
            }
            segment_start = true;
            at += 1;
        } else if segment_start {
            if !(byte.is_ascii_alphabetic() || byte == b'_') {
                return false;
            }
            segment_start = false;
            at += 1;
        } else {
            if !(byte.is_ascii_alphanumeric() || byte == b'_') {
                return false;
            }
            at += 1;
        }
    }
    !segment_start
}

fn split_segments(word: &str) -> impl Iterator<Item = &str> + '_ {
    word.split("::").flat_map(|part| part.split('.'))
}

/// Query words written like code, with any `()` removed.
fn query_symbols(query: &str) -> impl Iterator<Item = &str> {
    query
        .split(|c: char| c.is_whitespace() || is_cjk(c))
        .filter(|word| !word.contains(['/', '@', '\\']))
        .flat_map(|word| word.split([',', '?', '!', '"', '\'', '`', '<', '>', '[', ']', ';', '=']))
        .filter_map(|word| {
            let word = word.trim_end_matches(['.', ':']);
            let (word, called) = match word.split_once('(') {
                Some((head, _)) => (head, true),
                None => (word.trim_end_matches(')'), false),
            };
            let mut segments = split_segments(word);
            let first = segments.next()?;
            if !is_identifier_segment(first) {
                return None;
            }
            let mut last = first;
            let mut count = 1usize;
            for segment in segments {
                if !is_identifier_segment(segment) {
                    return None;
                }
                last = segment;
                count += 1;
            }
            let code = if count > 1 {
                let suffix = last.to_ascii_lowercase();
                word.contains("::")
                    || (first.len() >= 2 && !FILE_SUFFIXES.contains(&suffix.as_str()))
            } else {
                is_snake(word)
                    || called
                    || (is_camel(word)
                        && !BRAND_WORDS.contains(&word.to_ascii_lowercase().as_str()))
            };
            (code && word.len() >= 3).then_some(word)
        })
}

fn may_have_title_symbols(title: &str) -> bool {
    let mut previous = 0u8;
    let mut hyphens = 0u8;
    for &byte in title.as_bytes() {
        if matches!(byte, b'.' | b':' | b'_')
            || !byte.is_ascii()
            || (previous.is_ascii_lowercase() && byte.is_ascii_uppercase())
        {
            return true;
        }
        hyphens = if byte == b'-' { hyphens + 1 } else { 0 };
        if hyphens >= 3 {
            return true;
        }
        previous = byte;
    }
    false
}

fn may_have_keyword_symbols(keywords: &str) -> bool {
    keywords.bytes().any(|b| b == b'.' || b == b'_')
}

#[inline(always)]
fn trim_symbol_word(word: &str) -> &str {
    let bytes = word.as_bytes();
    let mut cut = bytes.len();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'<' || byte == b'(' {
            cut = at;
            break;
        }
        at += 1;
    }
    let mut start = 0;
    while start < cut && !(bytes[start].is_ascii_alphanumeric() || bytes[start] == b'_') {
        start += 1;
    }
    let mut end = cut;
    while end > start && !(bytes[end - 1].is_ascii_alphanumeric() || bytes[end - 1] == b'_') {
        end -= 1;
    }
    &word[start..end]
}

#[inline(always)]
fn is_symbol_word(word: &str) -> bool {
    let bytes = word.as_bytes();
    let mut previous = 0u8;
    let mut first_camel = None;
    let mut has_underscore = false;
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'.' {
            return true;
        }
        if byte == b':' && previous == b':' {
            return true;
        }
        if byte == b'_' {
            has_underscore = true;
        }
        if first_camel.is_none() && previous.is_ascii_lowercase() && byte.is_ascii_uppercase() {
            first_camel = Some(at - 1);
        }
        previous = byte;
        at += 1;
    }
    (has_underscore && is_snake(word)) || matches!(first_camel, Some(at) if at >= 1)
}

#[inline(always)]
fn is_listed_symbol_word(word: &str) -> bool {
    let bytes = word.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'.' {
            return true;
        }
        at += 1;
    }
    is_snake(word)
}

#[inline(always)]
fn add_seen(seen: &mut FxHashMap<u32, u16>, group: u16, module: bool, name: &str) {
    seen.entry(symbol_hash(module, name))
        .and_modify(|found| {
            if *found != group {
                *found = AMBIGUOUS;
            }
        })
        .or_insert(group);
}

#[inline(always)]
fn record_identifier(seen: &mut FxHashMap<u32, u16>, group: u16, word: &str) {
    if !is_path_identifier(word) {
        return;
    }
    let bytes = word.as_bytes();
    let mut start = 0;
    let mut at = 0;
    let mut single = true;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b':' {
            if word.len() - start >= 5 {
                add_seen(seen, group, false, &word[start..]);
            }
            at += 2;
            start = at;
            single = false;
        } else if byte == b'.' {
            if word.len() - start >= 5 {
                add_seen(seen, group, false, &word[start..]);
            }
            at += 1;
            start = at;
            single = false;
        } else {
            at += 1;
        }
    }
    let rest = &word[start..];
    let distinctive = single || is_snake(rest) || is_camel(rest);
    if rest.len() >= 5 && distinctive {
        add_seen(seen, group, false, rest);
    }
}

#[inline(always)]
fn is_ascii_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// Records the identifiers a row documents for unprefixed lookups.
fn index_symbols(seen: &mut FxHashMap<u32, u16>, group: u16, title: &str, keywords: &str) {
    let check_title = may_have_title_symbols(title);
    let check_keywords = may_have_keyword_symbols(keywords);
    if !check_title && !check_keywords {
        return;
    }
    // Sphinx module pages are titled "asyncio — Asynchronous I/O".
    if check_title {
        let mut words = title.split_whitespace();
        if let (Some(first), Some("—" | "---" | "–")) = (words.next(), words.next())
            && is_path_identifier(first)
        {
            add_seen(seen, group, true, first);
        }
        if title.is_ascii() {
            let bytes = title.as_bytes();
            let mut at = 0;
            while at < bytes.len() {
                while at < bytes.len() && is_ascii_space(bytes[at]) {
                    at += 1;
                }
                let start = at;
                while at < bytes.len() && !is_ascii_space(bytes[at]) {
                    at += 1;
                }
                if start < at {
                    let raw = &title[start..at];
                    if is_symbol_word(raw) {
                        let word = trim_symbol_word(raw);
                        if is_symbol_word(word) {
                            record_identifier(seen, group, word);
                        }
                    }
                }
            }
        } else {
            for raw in title.split_whitespace() {
                if is_symbol_word(raw) {
                    let word = trim_symbol_word(raw);
                    if is_symbol_word(word) {
                        record_identifier(seen, group, word);
                    }
                }
            }
        }
    }
    if check_keywords {
        if keywords.is_ascii() {
            let bytes = keywords.as_bytes();
            let mut at = 0;
            while at < bytes.len() {
                while at < bytes.len() && is_ascii_space(bytes[at]) {
                    at += 1;
                }
                let start = at;
                while at < bytes.len() && !is_ascii_space(bytes[at]) {
                    at += 1;
                }
                if start < at && is_listed_symbol_word(&keywords[start..at]) {
                    record_identifier(seen, group, &keywords[start..at]);
                }
            }
        } else {
            for word in keywords.split_whitespace() {
                if is_listed_symbol_word(word) {
                    record_identifier(seen, group, word);
                }
            }
        }
    }
}

fn path_depth(url: &str) -> usize {
    url.trim_end_matches('/').matches('/').count()
}

/// Host of a catalog URL, without scheme, path, query or fragment.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

/// Score shift for pages the query did not ask for, or asked for by kind.
fn page_kind_bias(
    url: &str,
    query_lower: &str,
    wants_tutorial: bool,
    wants_off_topic: bool,
    wants_glossary: bool,
) -> f64 {
    let path = url.split_once("://").map_or(url, |(_, rest)| rest);
    let has = |dir: &str| path.contains(dir);
    let has_ci = |dir: &[u8]| {
        path.as_bytes()
            .windows(dir.len())
            .any(|window| window.eq_ignore_ascii_case(dir))
    };
    let has_word = |cue: &str| {
        query_lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == cue)
    };
    let mut bias = 0.0;
    if !wants_off_topic && (has("/faq/") || has("/c-api/")) {
        bias -= OFF_TOPIC_PENALTY;
    }
    if !wants_off_topic && !wants_glossary && has_ci(b"/glossary/") {
        bias -= GLOSSARY_PENALTY;
    }
    if !wants_off_topic {
        let docker_ai = has("docs.docker.com/ai/")
            && ![
                "ai", "agent", "agents", "model", "models", "mcp", "llm", "sandbox", "gordon",
            ]
            .iter()
            .any(|cue| has_word(cue));
        let laravel_side = has("laravel.com/")
            && [
                "/php/docs/",
                "/go/docs/",
                "/rust/docs/",
                "/cloud/docs/",
                "/forge/docs/",
                "/inertia/docs/",
            ]
            .iter()
            .any(|p| has(p))
            && !["php", "go", "rust", "cloud", "forge", "inertia"]
                .iter()
                .any(|cue| has_word(cue));
        let pytorch_notes = has("docs.pytorch.org/docs/stable/notes/")
            && !["note", "notes", "randomness", "reproducibility"]
                .iter()
                .any(|cue| has_word(cue));
        let mdn_in_alignment = has("developer.mozilla.org/")
            && has("/CSS/Guides/Box_alignment/In_")
            && !has_word("alignment");
        if docker_ai || laravel_side || pytorch_notes || mdn_in_alignment {
            bias -= OFF_TOPIC_PENALTY;
        }
        if has("git-scm.com/book/ja/v2/ch00/") && !has_word("book") {
            bias -= 0.24;
        }
        if has("doc.rust-lang.org/std/")
            && has("Error.html")
            && !["error", "errors", "err", "エラー", "例外"]
                .iter()
                .any(|cue| query_lower.contains(cue))
        {
            bias -= 0.14;
        }
        if has("doc.rust-lang.org/std/intrinsics/")
            && !has_word("intrinsics")
            && !has_word("intrinsic")
        {
            bias -= 0.25;
        }
        if has("docs.docker.com/reference/cli/docker/container/") {
            bias += 0.06;
        }
    }
    if wants_tutorial && (has("/tutorial/") || has("/guide/")) {
        bias += TUTORIAL_LIFT;
    }
    if (query_lower.contains("how to") || query_lower.contains("how-to"))
        && (has("/how-to/") || has("/howto/"))
    {
        bias += TUTORIAL_LIFT;
    }
    bias
}

fn is_hiragana(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x309f)
}

fn is_japanese(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xac00..=0xd7ff)
}

fn is_cjk(c: char) -> bool {
    is_japanese(c) || is_hangul(c)
}

/// True for Kana/Kanji queries without Hangul, so Korean never selects `/ja/` pages.
fn is_japanese_script(query: &str) -> bool {
    !query.chars().any(is_hangul) && query.chars().any(is_japanese)
}

fn is_valid_catalog_url(url: &str) -> bool {
    let bytes = url.as_bytes();
    let rest = if bytes.len() >= 8 && &bytes[..8] == b"https://" {
        &bytes[8..]
    } else if bytes.len() >= 7 && &bytes[..7] == b"http://" {
        &bytes[7..]
    } else {
        return false;
    };
    let mut host = 0;
    while host < rest.len() && !matches!(rest[host], b'/' | b'?' | b'#') {
        host += 1;
    }
    if host == 0 {
        return false;
    }
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte <= b' ' || byte == 0x7f || matches!(byte, b'<' | b'>' | b'{' | b'}') {
            return false;
        }
        at += 1;
    }
    true
}

type Concept = (&'static str, Vec<String>);

static CONCEPT_INDEX: LazyLock<Vec<Concept>> = LazyLock::new(|| {
    let mut index = BTreeMap::<&str, Vec<String>>::new();
    for &(source, aliases) in CJK_TERMS {
        index.insert(
            source,
            aliases.iter().map(|&word| word.to_owned()).collect(),
        );
    }
    for &group in crate::query::CONCEPTS
        .iter()
        .chain(crate::query::TECH_CONCEPTS.iter())
    {
        for &source in group.iter().filter(|word| word.chars().all(is_cjk)) {
            let aliases = index.entry(source).or_default();
            for alias in group.iter().filter(|word| word.is_ascii()) {
                // A single posting must represent the whole alias, never part of a phrase.
                if let [token] = tokens(alias).as_slice()
                    && !aliases.contains(token)
                {
                    aliases.push(token.clone());
                }
            }
        }
    }
    index.into_iter().collect()
});

fn aliases(word: &[u8]) -> Option<&'static [String]> {
    CONCEPT_INDEX
        .binary_search_by_key(&word, |(source, _)| source.as_bytes())
        .ok()
        .map(|i| CONCEPT_INDEX[i].1.as_slice())
}

fn split_cjk_word<'a>(word: &'a str, words: &mut Vec<&'a str>) {
    let mut start = 0;
    let mut previous_cjk = false;
    for (i, c) in word.char_indices() {
        if i < start {
            continue;
        }
        let cjk = is_cjk(c);
        let filler = if cjk {
            GENERIC_CJK.iter().find(|&&s| word[i..].starts_with(s))
        } else {
            None
        };
        // Project names can abut a topic or a particle without a space.
        if cjk != previous_cjk || filler.is_some() {
            if start < i {
                words.push(&word[start..i]);
            }
            start = i + filler.map_or(0, |s| s.len());
        }
        previous_cjk = cjk;
    }
    if start < word.len() {
        words.push(&word[start..]);
    }
}

/// Tokenizes query fragments after concept extraction, skipping pure-hiragana noise.
fn push_query_fragment_tokens(fragment: &str, out: &mut Tokens) {
    if !fragment.chars().any(is_hiragana) {
        tokens_into(fragment, out);
        return;
    }
    for part in fragment.split(is_hiragana).filter(|part| !part.is_empty()) {
        tokens_into(part, out);
    }
}

fn query_tokens_into(word: &str, out: &mut Tokens) {
    let mut start = 0;
    for (i, c) in word.char_indices() {
        if i < start || !is_cjk(c) {
            continue;
        }
        let first = &word[i..i + c.len_utf8()];
        let from = CONCEPT_INDEX.partition_point(|(source, _)| *source < first);
        let matched = CONCEPT_INDEX[from..]
            .iter()
            .take_while(|(source, _)| source.starts_with(c))
            .filter(|(source, _)| word[i..].starts_with(source))
            .max_by_key(|(source, _)| source.len());
        if let Some(&(source, _)) = matched {
            push_query_fragment_tokens(&word[start..i], out);
            // Keep the longest concept intact so aliases share one coverage weight.
            let offset = out.bytes.len();
            out.bytes.extend_from_slice(source.as_bytes());
            out.spans.push((offset as u32, out.bytes.len() as u32));
            start = i + source.len();
        }
    }
    push_query_fragment_tokens(&word[start..], out);
}

#[derive(Default)]
struct Tokens {
    bytes: Vec<u8>,
    spans: Vec<(u32, u32)>,
}

impl Tokens {
    fn clear(&mut self) {
        self.bytes.clear();
        self.spans.clear();
    }

    fn iter(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.spans
            .iter()
            .map(|&(start, end)| (start, &self.bytes[start as usize..end as usize]))
    }
}

#[inline(always)]
fn flush_token(out: &mut Tokens, start: usize) {
    if start == out.bytes.len() {
        return;
    }
    let word = &out.bytes[start..];
    if word.len() >= 4
        && word.ends_with(b"s")
        && !matches!(word[word.len() - 2], b's' | b'u' | b'i')
    {
        out.bytes.pop();
    }
    out.spans.push((start as u32, out.bytes.len() as u32));
}

fn tokens_ascii_into(bytes: &[u8], out: &mut Tokens) -> bool {
    let mut start = out.bytes.len();
    for &byte in bytes {
        if byte >= 0x80 {
            return false;
        }
        if byte.is_ascii_alphanumeric() {
            out.bytes.push(byte.to_ascii_lowercase());
        } else {
            flush_token(out, start);
            start = out.bytes.len();
        }
    }
    flush_token(out, start);
    true
}

fn tokens_into(text: &str, out: &mut Tokens) {
    let saved_bytes = out.bytes.len();
    let saved_spans = out.spans.len();
    if tokens_ascii_into(text.as_bytes(), out) {
        return;
    }
    out.bytes.truncate(saved_bytes);
    out.spans.truncate(saved_spans);
    let mut previous: Option<char> = None;
    let mut start = out.bytes.len();
    let mut buf = [0; 4];
    // Greek final sigma needs context, which char::to_lowercase lacks.
    let lower;
    let text = if text.contains('Σ') {
        lower = text.to_lowercase();
        &lower
    } else {
        text
    };
    for c in text.chars().flat_map(char::to_lowercase).chain([' ']) {
        let cjk = is_cjk(c);
        if !cjk && c.is_alphanumeric() {
            out.bytes
                .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            previous = None;
            continue;
        }
        flush_token(out, start);
        start = out.bytes.len();
        if cjk {
            if let Some(before) = previous {
                out.bytes
                    .extend_from_slice(before.encode_utf8(&mut buf).as_bytes());
                out.bytes
                    .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                out.spans.push((start as u32, out.bytes.len() as u32));
                start = out.bytes.len();
            }
            previous = Some(c);
        } else {
            previous = None;
        }
    }
}

fn tokens(text: &str) -> Vec<String> {
    let mut out = Tokens::default();
    tokens_into(text, &mut out);
    out.iter()
        .map(|(_, word)| str::from_utf8(word).unwrap().to_owned())
        .collect()
}

static LOADED: OnceLock<Option<Catalog>> = OnceLock::new();

fn catalog() -> Option<&'static Catalog> {
    LOADED.get_or_init(|| load(CATALOG)).as_ref()
}

fn load(compressed: &[u8]) -> Option<Catalog> {
    index(|| BufReader::new(flate2::read::GzDecoder::new(compressed)))
        .inspect_err(|error| tracing::warn!(%error, "documentation catalog is unreadable"))
        .ok()
}

const CHUNK_CAP: usize = 11;

// Linked varint chunk keeping total size at 16 bytes with zero padding.
struct PostingChunk {
    next: u32,
    len: u8,
    data: [u8; CHUNK_CAP],
}

#[derive(Clone, Copy, Default)]
struct Term {
    start: u32,
    end: u32,
    /// Encoded posting bytes; 0 marks a free slot.
    size: u32,
    last: u32,
    head: u32,
    tail: u32,
}

impl Term {
    fn word(self, bytes: &[u8]) -> &[u8] {
        &bytes[self.start as usize..self.end as usize]
    }
}

// Linear probing keeps all temporary keys and varints in flat arenas.
#[derive(Default)]
struct Counts {
    bytes: Vec<u8>,
    slots: Vec<Term>,
    chunks: Vec<PostingChunk>,
    len: usize,
}

impl Counts {
    #[inline(always)]
    fn push_byte(&mut self, tail: &mut u32, byte: u8) {
        let index = *tail as usize;
        if usize::from(self.chunks[index].len) < CHUNK_CAP {
            let chunk = &mut self.chunks[index];
            let len = usize::from(chunk.len);
            chunk.data[len] = byte;
            chunk.len = (len + 1) as u8;
        } else {
            let next = self.chunks.len() as u32;
            self.chunks[index].next = next;
            let mut data = [0; CHUNK_CAP];
            data[0] = byte;
            self.chunks.push(PostingChunk {
                next: u32::MAX,
                len: 1,
                data,
            });
            *tail = next;
        }
    }

    #[inline(always)]
    fn slot(&self, word: &[u8]) -> usize {
        let mut hasher = FxHasher::default();
        hasher.write(word);
        let mask = self.slots.len() - 1;
        let mut i = hasher.finish() as usize & mask;
        loop {
            let term = &self.slots[i];
            if term.size == 0 || term.word(&self.bytes) == word {
                return i;
            }
            i = (i + 1) & mask;
        }
    }

    /// Records one posting; rows arrive in order, so its delta is final.
    #[inline(always)]
    fn add(&mut self, word: &[u8], value: u32) {
        if self.len * 2 >= self.slots.len() {
            let size = (self.slots.len() * 2).max(64);
            let old = std::mem::replace(&mut self.slots, vec![Term::default(); size]);
            for term in old.into_iter().filter(|t| t.size != 0) {
                let i = self.slot(term.word(&self.bytes));
                self.slots[i] = term;
            }
        }
        let i = self.slot(word);
        let mut delta;
        let mut tail;
        if self.slots[i].size == 0 {
            let head = self.chunks.len() as u32;
            self.chunks.push(PostingChunk {
                next: u32::MAX,
                len: 0,
                data: [0; CHUNK_CAP],
            });
            let start = self.bytes.len() as u32;
            self.bytes.extend_from_slice(word);
            self.len += 1;
            self.slots[i] = Term {
                start,
                end: start + word.len() as u32,
                size: 0,
                last: value,
                head,
                tail: head,
            };
            delta = value;
            tail = head;
        } else {
            let slot = &mut self.slots[i];
            delta = value - slot.last;
            slot.last = value;
            tail = slot.tail;
        }
        let mut written = 0u32;
        while delta >= 0x80 {
            self.push_byte(&mut tail, delta as u8 | 0x80);
            delta >>= 7;
            written += 1;
        }
        self.push_byte(&mut tail, delta as u8);
        written += 1;
        let slot = &mut self.slots[i];
        slot.size += written;
        slot.tail = tail;
    }

    /// Fills the dictionary and postings in one pass.
    fn finish(mut self, catalog: &mut Catalog) {
        self.slots.retain(|t| t.size != 0);
        self.slots.sort_unstable_by_key(|t| t.word(&self.bytes));
        let total: usize = self.slots.iter().map(|t| t.size as usize).sum();
        catalog.terms = Vec::with_capacity(self.bytes.len());
        catalog.term_starts = Vec::with_capacity(self.len + 1);
        catalog.posting_starts = Vec::with_capacity(self.len + 1);
        let mut postings = Vec::with_capacity(total);
        for term in self.slots {
            catalog.term_starts.push(catalog.terms.len() as u32);
            catalog.terms.extend_from_slice(term.word(&self.bytes));
            catalog.posting_starts.push(postings.len() as u32);
            let mut cur = term.head;
            while cur != u32::MAX {
                let chunk = &self.chunks[cur as usize];
                postings.extend_from_slice(&chunk.data[..usize::from(chunk.len)]);
                cur = chunk.next;
            }
        }
        catalog.term_starts.push(catalog.terms.len() as u32);
        catalog.posting_starts.push(postings.len() as u32);
        catalog.postings = postings.into_boxed_slice();
    }
}

struct Record<'a> {
    names: &'a str,
    japanese: bool,
    url: &'a str,
    title: &'a str,
    keywords: &'a str,
    title_count: usize,
    title_end: u32,
    tokens: &'a Tokens,
}

fn dedup_spans(tokens: &mut Tokens) {
    let Tokens { bytes, spans } = tokens;
    if spans.len() <= 1 {
        return;
    }
    if spans.len() <= 16 {
        let mut kept = 0;
        for read in 0..spans.len() {
            let (start, end) = spans[read];
            let word = &bytes[start as usize..end as usize];
            let duplicate = spans[..kept]
                .iter()
                .any(|&(s, e)| &bytes[s as usize..e as usize] == word);
            if !duplicate {
                spans[kept] = (start, end);
                kept += 1;
            }
        }
        spans.truncate(kept);
    } else {
        let word = |&(start, end): &(u32, u32)| &bytes[start as usize..end as usize];
        spans.sort_unstable_by_key(|span| (word(span), span.0));
        spans.dedup_by_key(|span| word(span));
    }
}

fn parse_fields(line: &str) -> Option<(&str, &str, &str, &str, &str)> {
    let raw = line.as_bytes();
    let mut end = raw.len();
    while end > 0 && matches!(raw[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    let text = &line[..end];
    let bytes = text.as_bytes();
    let mut tabs = [0usize; 4];
    let mut found = 0;
    let mut at = 0;
    while at < bytes.len() && found < 4 {
        if bytes[at] == b'\t' {
            tabs[found] = at;
            found += 1;
        }
        at += 1;
    }
    if found < 3 {
        return None;
    }
    let names = &text[..tabs[0]];
    let language = &text[tabs[0] + 1..tabs[1]];
    let url = &text[tabs[1] + 1..tabs[2]];
    let (title, keywords) = if found == 3 {
        (&text[tabs[2] + 1..], "")
    } else {
        (&text[tabs[2] + 1..tabs[3]], &text[tabs[3] + 1..])
    };
    Some((names, language, url, title, keywords))
}

fn is_url_noise(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    if bytes.len() > 10 {
        return false;
    }
    let mut lower = [0u8; 10];
    for (dst, &src) in lower.iter_mut().zip(bytes) {
        *dst = src.to_ascii_lowercase();
    }
    matches!(
        &lower[..bytes.len()],
        b"docs"
            | b"doc"
            | b"en"
            | b"ja"
            | b"ko"
            | b"zh"
            | b"us"
            | b"jp"
            | b"kr"
            | b"cn"
            | b"www"
            | b"html"
            | b"htm"
            | b"index"
            | b"latest"
            | b"stable"
            | b"current"
            | b"reference"
            | b"ref"
            | b"api"
            | b"web"
            | b"std"
            | b"library"
            | b"book"
            | b"manual"
            | b"guide"
            | b"guides"
            | b"topics"
            | b"howto"
            | b"struct"
            | b"enum"
            | b"trait"
            | b"fn"
            | b"macro"
            | b"type"
            | b"mod"
            | b"module"
            | b"class"
            | b"method"
            | b"function"
            | b"global"
            | b"objects"
            | b"operations"
            | b"version"
            | b"projects"
            | b"core"
            | b"pages"
            | b"page"
            | b"man"
    )
}

fn is_skipped_url_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    if bytes.len() < 2 || bytes.iter().all(u8::is_ascii_digit) {
        return true;
    }
    let rest = if bytes.len() >= 3 && bytes[..2].eq_ignore_ascii_case(b"ch") {
        &bytes[2..]
    } else if bytes[0].eq_ignore_ascii_case(&b'v') {
        &bytes[1..]
    } else {
        return false;
    };
    rest.iter().all(u8::is_ascii_digit)
}

/// Indexes non-boilerplate URL path segments and camelCase sub-words as keyword tokens.
fn url_path_tokens_into(url: &str, out: &mut Tokens) {
    let Some((_, after_scheme)) = url.split_once("://") else {
        return;
    };
    let before_query = after_scheme
        .split(['?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let Some((_, mut path)) = before_query.split_once('/') else {
        return;
    };
    path = path.trim_end_matches('/');
    if let Some(stripped) = path
        .strip_suffix(".html")
        .or_else(|| path.strip_suffix(".htm"))
        .or_else(|| path.strip_suffix(".md"))
    {
        path = stripped.trim_end_matches('/');
    }
    for seg in path.split(|c: char| !c.is_ascii_alphanumeric()) {
        if is_skipped_url_segment(seg) {
            continue;
        }
        if !is_url_noise(seg) {
            tokens_into(seg, out);
        }
        let bytes = seg.as_bytes();
        let mut start = 0;
        for i in 1..bytes.len() {
            let split = (!bytes[i - 1].is_ascii_uppercase() && bytes[i].is_ascii_uppercase())
                || (bytes[i - 1].is_ascii_uppercase()
                    && bytes[i].is_ascii_uppercase()
                    && bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase));
            if split {
                let sub = &seg[start..i];
                if !is_skipped_url_segment(sub) && !is_url_noise(sub) {
                    tokens_into(sub, out);
                }
                start = i;
            }
        }
        if start > 0 {
            let sub = &seg[start..];
            if !is_skipped_url_segment(sub) && !is_url_noise(sub) {
                tokens_into(sub, out);
            }
        }
    }
}

/// Emits lowercase subtokens for CamelCase identifiers in `text`.
fn camel_subtokens_into(text: &str, out: &mut Tokens) {
    for word in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        let bytes = word.as_bytes();
        if bytes.len() < 4 || !bytes[1..].iter().any(u8::is_ascii_uppercase) {
            continue;
        }
        let mut start = 0;
        for i in 1..bytes.len() {
            let split = (!bytes[i - 1].is_ascii_uppercase() && bytes[i].is_ascii_uppercase())
                || (bytes[i - 1].is_ascii_uppercase()
                    && bytes[i].is_ascii_uppercase()
                    && bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase));
            if split {
                let sub = &word[start..i];
                if sub.len() >= 2 {
                    tokens_into(sub, out);
                }
                start = i;
            }
        }
        if start > 0 {
            let sub = &word[start..];
            if sub.len() >= 2 {
                tokens_into(sub, out);
            }
        }
    }
}

fn read_rows(
    mut reader: impl BufRead,
    mut visit: impl FnMut(u32, Record<'_>) -> io::Result<()>,
) -> io::Result<usize> {
    let mut line = String::new();
    let mut tokens = Tokens::default();
    let mut row = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let Some((names, language, url, title, keywords)) = parse_fields(&line) else {
            continue;
        };
        if !is_valid_catalog_url(url) {
            continue;
        }
        tokens.clear();
        tokens_into(title, &mut tokens);
        let title_count = tokens.spans.len();
        let title_end = tokens.bytes.len() as u32;
        camel_subtokens_into(title, &mut tokens);
        tokens_into(keywords, &mut tokens);
        // Only index ASCII URL-path tokens on non-Japanese rows so localized copies
        // do not inflate document frequency for English-only searches.
        if language != "ja" {
            url_path_tokens_into(url, &mut tokens);
        }
        // Keep the first occurrence so title matches take priority over keywords.
        dedup_spans(&mut tokens);
        visit(
            row,
            Record {
                names,
                japanese: language == "ja",
                url,
                title,
                keywords,
                title_count,
                title_end,
                tokens: &tokens,
            },
        )?;
        row += 1;
    }
    Ok(row as usize)
}

type EntryKey = (u8, u8, usize, usize, u32);

/// Marketing or event path segments that never make a project entry point.
const BAD_PATH_SEGMENTS: &[&[u8]] = &[
    b"faq",
    b"c-api",
    b"conf",
    b"blog",
    b"events",
    b"showcase",
    b"pricing",
    b"careers",
    b"about",
    b"changelog",
    b"security",
    b"telemetry",
    b"enterprise",
    b"contact",
];

/// Doc landing suffixes that rank like directory roots.
const DOC_LANDING_SUFFIXES: &[&[u8]] = &[
    b"/docs",
    b"/doc",
    b"/guide",
    b"/manual",
    b"/reference",
    b"/book",
    b"/handbook",
];

#[inline(always)]
fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    #[cfg(feature = "native-kernels")]
    {
        if needle.iter().all(|b| b.is_ascii_lowercase()) {
            return crate::native_kernels::memmem_ci(haystack, needle).is_some();
        }
    }
    let first = needle[0];
    let last_start = haystack.len() - needle.len();
    for at in 0..=last_start {
        if haystack[at].eq_ignore_ascii_case(&first)
            && haystack[at + 1..at + needle.len()]
                .iter()
                .zip(&needle[1..])
                .all(|(&a, &b)| a.eq_ignore_ascii_case(&b))
        {
            return true;
        }
    }
    false
}

#[inline(always)]
fn ends_with_ascii_ci(haystack: &[u8], suffix: &[u8]) -> bool {
    let Some(start) = haystack.len().checked_sub(suffix.len()) else {
        return false;
    };
    contains_ascii_ci(&haystack[start..], suffix)
}

fn entry_key(url: &str, row: u32) -> EntryKey {
    let bytes = url.as_bytes();
    let mut query_end = bytes.len();
    let mut slashes = 0usize;
    let mut bad_segment = false;
    for at in 0..bytes.len() {
        let byte = bytes[at];
        if query_end == bytes.len() && (byte == b'?' || byte == b'#') {
            query_end = at;
        }
        if byte == b'/' {
            slashes += 1;
            if at < query_end {
                let rest = &bytes[at + 1..query_end];
                for segment in BAD_PATH_SEGMENTS {
                    if rest.len() >= segment.len()
                        && rest[..segment.len()].eq_ignore_ascii_case(segment)
                        && (rest.len() == segment.len() || rest[segment.len()] == b'/')
                    {
                        bad_segment = true;
                        break;
                    }
                }
            }
        }
    }
    let without_query = &bytes[..query_end];
    let n = without_query.len();
    let bad_extension = n >= 4 && without_query[n - 4] == b'.' && {
        let ext = &without_query[n - 3..];
        ext.eq_ignore_ascii_case(b"svg")
            || ext.eq_ignore_ascii_case(b"png")
            || ext.eq_ignore_ascii_case(b"jpg")
            || ext.eq_ignore_ascii_case(b"gif")
            || ext.eq_ignore_ascii_case(b"pdf")
    };
    let bad_kind = u8::from(bad_segment || bad_extension);
    let is_dir_or_index = ends_with_ascii_ci(without_query, b"/")
        || ends_with_ascii_ci(without_query, b"/index.html")
        || ends_with_ascii_ci(without_query, b"/index.htm")
        || DOC_LANDING_SUFFIXES
            .iter()
            .any(|suffix| ends_with_ascii_ci(without_query, suffix));
    let non_index = u8::from(!is_dir_or_index);
    let path = url.trim_end_matches("index.html").trim_end_matches('/');
    let removed = &bytes[path.len()..];
    let depth = slashes - removed.iter().filter(|&&b| b == b'/').count();
    (bad_kind, non_index, depth, path.len(), row)
}

struct PendingRow {
    project: usize,
    url_start: u32,
    url_end: u32,
    title_start: u32,
    title_end: u32,
    flags: u8,
}

fn compress_block(raw: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(raw)?;
    encoder.finish()
}

fn flush_blocks(
    catalog: &mut Catalog,
    pending: &mut Vec<PendingRow>,
    pending_text: &mut String,
    raw_blocks: &mut Vec<u8>,
    blocks: &mut Vec<u8>,
    flush_tail: bool,
) -> io::Result<()> {
    raw_blocks.clear();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut flushed = 0;
    while pending.len() - flushed >= BLOCK_ROWS || (flush_tail && flushed < pending.len()) {
        let count = (pending.len() - flushed).min(BLOCK_ROWS);
        let base = raw_blocks.len();
        for item in &pending[flushed..flushed + count] {
            let url = &pending_text[item.url_start as usize..item.url_end as usize];
            let mut flags = item.flags;
            let mut suffix = &url[catalog.projects[item.project].prefix.len()..];
            if let Some(short) = suffix.strip_suffix(".html") {
                flags |= HTML;
                suffix = short;
            }
            catalog.row_flags.push(flags);
            let offset = u16::try_from(raw_blocks.len() - base)
                .map_err(|_| io::Error::other("oversized rows"))?;
            catalog.block_row_offsets.push(offset);
            raw_blocks.extend_from_slice(suffix.as_bytes());
            raw_blocks.push(b'\t');
            let title = &pending_text[item.title_start as usize..item.title_end as usize];
            raw_blocks.extend_from_slice(title.as_bytes());
        }
        ranges.push((base, raw_blocks.len()));
        flushed += count;
    }
    if !ranges.is_empty() {
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(16)
            .min(ranges.len());
        if workers > 1 {
            let chunk = ranges.len().div_ceil(workers);
            let mut outputs: Vec<Vec<u8>> = vec![Vec::new(); ranges.len()];
            let result: io::Result<()> = std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for (part, out) in outputs.chunks_mut(chunk).enumerate() {
                    let first = part * chunk;
                    let part_ranges = &ranges[first..first + out.len()];
                    let raw = &*raw_blocks;
                    handles.push(scope.spawn(move || -> io::Result<()> {
                        for (slot, &(start, end)) in out.iter_mut().zip(part_ranges) {
                            *slot = compress_block(&raw[start..end])?;
                        }
                        Ok(())
                    }));
                }
                for handle in handles {
                    handle
                        .join()
                        .map_err(|_| io::Error::other("block compression panicked"))??;
                }
                Ok(())
            });
            result?;
            for output in outputs {
                catalog.block_starts.push(blocks.len() as u32);
                blocks.extend_from_slice(&output);
            }
        } else {
            for &(start, end) in &ranges {
                let output = compress_block(&raw_blocks[start..end])?;
                catalog.block_starts.push(blocks.len() as u32);
                blocks.extend_from_slice(&output);
            }
        }
    }
    if flushed > 0 {
        let keep_from = pending
            .get(flushed)
            .map_or(pending_text.len(), |row| row.url_start as usize);
        if keep_from > 0 {
            pending_text.drain(..keep_from);
            let shift = keep_from as u32;
            for item in &mut pending[flushed..] {
                item.url_start -= shift;
                item.url_end -= shift;
                item.title_start -= shift;
                item.title_end -= shift;
            }
        }
        pending.drain(..flushed);
    }
    Ok(())
}

fn index<R: BufRead>(reader: impl Fn() -> R) -> io::Result<Catalog> {
    let mut catalog = Catalog::default();
    let mut counts = Counts {
        slots: vec![Term::default(); 1 << 17],
        ..Counts::default()
    };
    counts.bytes.reserve(1 << 19);
    counts.chunks.reserve(1 << 17);
    let mut current = String::new();
    let mut prefix = String::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut entry_keys: Vec<[Option<EntryKey>; 2]> = Vec::new();
    let mut groups: FxHashMap<Box<str>, u16> = FxHashMap::default();
    // Sized once: regrowing load buffers leaves freed pages resident.
    let mut symbols: FxHashMap<u32, u16> =
        FxHashMap::with_capacity_and_hasher(1 << 16, BuildHasherDefault::default());
    // Buffer only the active project plus a partial block until its prefix stabilizes.
    let mut pending: Vec<PendingRow> = Vec::new();
    let mut pending_text = String::new();
    let mut block = Vec::new();
    let mut blocks = Vec::new();
    read_rows(reader(), |row, record| {
        if row == 0 || current != record.names {
            if let Some(previous) = catalog.projects.last_mut() {
                previous.prefix = prefix.as_str().into();
                previous.hosts = hosts.iter().map(|h| h.as_str().into()).collect();
                flush_blocks(
                    &mut catalog,
                    &mut pending,
                    &mut pending_text,
                    &mut block,
                    &mut blocks,
                    false,
                )?;
            }
            current.clear();
            current.push_str(record.names);
            hosts.clear();
            let id = catalog.projects.len();
            for name in record.names.split(',') {
                catalog.names.entry(name.into()).or_default().push(id);
            }
            let group = match groups.get(record.names) {
                Some(&group) => group,
                None => {
                    let group = catalog.groups.len() as u16;
                    let name: Box<str> = record.names.into();
                    groups.insert(name.clone(), group);
                    catalog.groups.push(name);
                    group
                }
            };
            prefix.clear();
            prefix.push_str(record.url);
            catalog.projects.push(Project {
                start: row,
                group,
                ..Project::default()
            });
            entry_keys.push([None, None]);
        }
        let project_id = catalog.projects.len() - 1;
        let project = catalog.projects.last_mut().unwrap();
        project.end = row + 1;
        let host = host_of(record.url);
        if !hosts.iter().any(|seen| seen == host) {
            hosts.push(host.to_string());
        }
        if !record.url.starts_with(&prefix) {
            let mut common = prefix
                .bytes()
                .zip(record.url.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            while !prefix.is_char_boundary(common) {
                common -= 1;
            }
            prefix.truncate(common);
        }
        index_symbols(&mut symbols, project.group, record.title, record.keywords);
        let lang = record.japanese as usize;
        let ranked = entry_key(record.url, row);
        let best = &mut entry_keys.last_mut().unwrap()[lang];
        if best.is_none_or(|prev| ranked < prev) {
            *best = Some(ranked);
            project.entries[lang] = Some((ranked.2, ranked.3, row));
        }
        for (start, word) in record.tokens.iter() {
            counts.add(word, (row << 1) | u32::from(start < record.title_end));
        }
        let mut flags = record.title_count.min(TOKEN_MASK as usize) as u8;
        if record.japanese {
            flags |= JAPANESE;
        }
        let url_start = pending_text.len() as u32;
        pending_text.push_str(record.url);
        let url_end = pending_text.len() as u32;
        let title_start = pending_text.len() as u32;
        pending_text.push_str(record.title);
        let title_end = pending_text.len() as u32;
        pending.push(PendingRow {
            project: project_id,
            url_start,
            url_end,
            title_start,
            title_end,
            flags,
        });
        Ok(())
    })?;
    if let Some(last) = catalog.projects.last_mut() {
        last.prefix = prefix.as_str().into();
        last.hosts = hosts.iter().map(|h| h.as_str().into()).collect();
        flush_blocks(
            &mut catalog,
            &mut pending,
            &mut pending_text,
            &mut block,
            &mut blocks,
            true,
        )?;
    }
    catalog.block_starts.push(blocks.len() as u32);
    catalog.blocks = blocks.into_boxed_slice();
    let mut unique: Vec<(u32, u16)> = symbols
        .into_iter()
        .filter(|&(_, group)| group != AMBIGUOUS)
        .collect();
    unique.sort_unstable();
    (catalog.symbol_hashes, catalog.symbol_groups) = unique.into_iter().unzip();
    counts.finish(&mut catalog);
    Ok(catalog)
}

/// Merge sorted `base` and `over` by row; `over` wins on the same row.
fn override_merge(base: &[(u32, bool)], over: &[(u32, bool)], out: &mut Vec<(u32, bool)>) {
    out.clear();
    out.reserve(base.len() + over.len());
    let (mut a, mut b) = (0, 0);
    while a < base.len() && b < over.len() {
        match base[a].0.cmp(&over[b].0) {
            std::cmp::Ordering::Less => {
                out.push(base[a]);
                a += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(over[b]);
                b += 1;
            }
            std::cmp::Ordering::Equal => {
                // A joined keyword hit must not downgrade a title match.
                out.push((over[b].0, over[b].1 | base[a].1));
                a += 1;
                b += 1;
            }
        }
    }
    out.extend_from_slice(&base[a..]);
    out.extend_from_slice(&over[b..]);
}

impl Catalog {
    fn term_id(&self, word: &[u8]) -> Option<usize> {
        let mut low = 0;
        let mut high = self.term_starts.len() - 1;
        while low < high {
            let mid = (low + high) / 2;
            let range = self.term_starts[mid] as usize..self.term_starts[mid + 1] as usize;
            match self.terms[range].cmp(word) {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    fn postings(&self, term: &[u8]) -> Postings<'_> {
        let bytes = self.term_id(term).map_or(&[][..], |id| {
            &self.postings[self.posting_starts[id] as usize..self.posting_starts[id + 1] as usize]
        });
        Postings { bytes, last: 0 }
    }

    fn decode_block(
        &self,
        id: usize,
        until: usize,
        buf: &mut Vec<u8>,
        inflate: &mut flate2::Decompress,
    ) {
        inflate.reset(true);
        buf.clear();
        let data = &self.blocks[self.block_starts[id] as usize..self.block_starts[id + 1] as usize];
        // Stop as soon as the furthest needed row end is available.
        loop {
            buf.reserve(4096);
            let consumed = inflate.total_in() as usize;
            let before = buf.len();
            let status = inflate
                .decompress_vec(&data[consumed..], buf, flate2::FlushDecompress::None)
                .expect("internally compressed block");
            if buf.len() >= until
                || status == flate2::Status::StreamEnd
                || (buf.len() == before && inflate.total_in() as usize == consumed)
            {
                break;
            }
        }
    }

    /// End offset of `row` within its block; `usize::MAX` marks the block end.
    fn row_end(&self, row: usize) -> usize {
        if (row + 1) % BLOCK_ROWS == 0 || row + 1 == self.row_flags.len() {
            usize::MAX
        } else {
            usize::from(self.block_row_offsets[row + 1])
        }
    }

    fn row(&self, row: usize, block: &[u8]) -> Row {
        let start = usize::from(self.block_row_offsets[row]);
        let end = self.row_end(row).min(block.len());
        // Decode only this row slice so partial inflate never splits a later row's UTF-8.
        let text = std::str::from_utf8(&block[start..end]).expect("internally compressed block");
        let (suffix, title) = text.split_once('\t').unwrap();
        let project = self.projects.partition_point(|p| p.end <= row as u32);
        let mut url = self.projects[project].prefix.to_string();
        url.push_str(suffix);
        if self.row_flags[row] & HTML != 0 {
            url.push_str(".html");
        }
        Row {
            url,
            title: title.to_owned(),
            project,
        }
    }

    /// The alias the row's own address spells out, e.g. "rust-lang".
    fn project_label(&self, row: &Row) -> &str {
        // A group lists aliases; the one the address spells reads best.
        let names = &self.groups[usize::from(self.projects[row.project].group)];
        let lower = row.url.to_ascii_lowercase();
        names
            .split(',')
            .filter(|name| lower.contains(*name))
            .max_by_key(|name| name.len())
            .or_else(|| names.split(',').next())
            .unwrap_or_default()
    }

    /// Returns the project and section path, e.g. "python documentation: tutorial".
    fn snippet(&self, row: &Row) -> String {
        let label = self.project_label(row);
        let address = row.url.split(['?', '#']).next().unwrap_or_default();
        let address = address.split_once("://").map_or("", |(_, rest)| rest);
        let mut parts: Vec<&str> = address
            .split('/')
            .skip(1)
            .map(|part| part.trim_end_matches(".html").trim_end_matches(".htm"))
            .filter(|part| {
                // Versions and locale folders say nothing about the page.
                !matches!(
                    part.to_ascii_lowercase().as_str(),
                    "" | "current" | "docs" | "en" | "en-us" | "index" | "ja" | "latest" | "stable"
                ) && !part.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            })
            .collect();
        parts.drain(..parts.len().saturating_sub(4));
        if parts.is_empty() {
            format!("{label} documentation: {}", row.title)
        } else {
            format!("{label} documentation: {}", parts.join(" › "))
        }
    }

    fn symbol_group(&self, module: bool, name: &str) -> Option<u16> {
        self.symbol_hashes
            .binary_search(&symbol_hash(module, name))
            .ok()
            .map(|i| self.symbol_groups[i])
    }

    /// Adds projects for bare identifiers; returns heads that named a project.
    fn symbol_projects(&self, query: &str, routed: &mut Routed) -> Vec<String> {
        let mut used_heads = Vec::new();
        for word in query_symbols(query) {
            if !is_path_identifier(word) {
                continue;
            }
            // Prefixes of "os.path.join": "os", then "os.path".
            let mut heads = Vec::new();
            let mut end = 0;
            let mut remaining = word;
            for segment in split_segments(word) {
                if remaining.len() == segment.len() {
                    break;
                }
                end += word[end..].find(segment).unwrap_or(0) + segment.len();
                heads.push(word[..end].to_ascii_lowercase());
                remaining = remaining[segment.len()..].trim_start_matches([':', '.']);
            }
            if let Some(head) = heads.first()
                && head.len() >= 3
                && !GENERIC_HEADS.contains(&head.as_str())
                && let Some(named) = self.names.get(head.as_str())
            {
                routed.projects.extend(named);
                let tail = word[head.len()..].trim_start_matches([':', '.']);
                routed.identifiers.push(tail.to_owned());
                used_heads.push(head.clone());
                continue;
            }
            // "std::fs::read_to_string" also tries its `::` suffixes.
            let mut group = self.symbol_group(false, word);
            let mut matched = word;
            let mut rest = word;
            while group.is_none()
                && let Some((_, tail)) = rest.split_once("::")
            {
                rest = tail;
                if rest.contains("::") || is_snake(rest) || is_camel(rest) {
                    group = self.symbol_group(false, rest);
                    matched = rest;
                }
            }
            let group = group.or_else(|| {
                heads
                    .iter()
                    .rev()
                    .find_map(|head| self.symbol_group(true, head))
            });
            if let Some(group) = group {
                routed.projects.extend(
                    (0..self.projects.len()).filter(|&id| self.projects[id].group == group),
                );
                routed.identifiers.push(matched.to_owned());
            }
        }
        used_heads
    }

    fn project_name(&self, word: &str) -> Option<&Vec<usize>> {
        self.names.get(word).or_else(|| {
            let (stem, extension) = word.rsplit_once('.')?;
            match extension {
                "toml" | "json" | "yaml" | "yml" | "cfg" | "ini" | "conf" => self.names.get(stem),
                _ => None,
            }
        })
    }

    fn route(&self, query: &str, lower: &str, cjk: bool, mut topic: impl FnMut(&str)) -> Routed {
        let mut words = Vec::new();
        for word in lower
            .split(|c: char| c.is_whitespace() || ",?!()\"'、。？".contains(c))
            .filter(|word| !word.is_empty())
        {
            if cjk {
                split_cjk_word(word, &mut words);
            } else {
                words.push(word);
            }
        }
        let mut projects: FxHashSet<usize> = FxHashSet::default();
        let mut used = vec![false; words.len()];
        let has_distro_download = words.iter().any(|w| {
            matches!(
                *w,
                "debian"
                    | "ubuntu"
                    | "fedora"
                    | "arch"
                    | "alpine"
                    | "centos"
                    | "rhel"
                    | "opensuse"
                    | "nixos"
                    | "gentoo"
                    | "mint"
            )
        }) && words
            .iter()
            .any(|w| matches!(*w, "download" | "install" | "iso" | "ダウンロード"));
        // Longer names first: "react native" is not "react".
        for size in (1..=3).rev() {
            for start in 0..(words.len() + 1).saturating_sub(size) {
                let span = start..start + size;
                if used[span.clone()].contains(&true) {
                    continue;
                }
                if size == 1 && words[start] == "linux" && has_distro_download {
                    continue;
                }
                let found = if size == 1 {
                    self.project_name(words[start])
                } else {
                    self.names.get(words[span.clone()].join(" ").as_str())
                };
                if let Some(found) = found {
                    projects.extend(found);
                    used[span].fill(true);
                }
            }
        }
        if projects.is_empty()
            && words.contains(&"unix")
            && words
                .iter()
                .any(|w| matches!(*w, "man" | "manual" | "command"))
            && let Some(found) = self.names.get("man7")
        {
            projects.extend(found);
            for (i, w) in words.iter().enumerate() {
                if *w == "unix" {
                    used[i] = true;
                }
            }
        }
        if cjk && projects.is_empty() {
            for (i, word) in words.iter().enumerate() {
                if let Some(names) = aliases(word.as_bytes())
                    && let Some(found) = names.iter().find_map(|name| self.names.get(name.as_str()))
                {
                    projects.extend(found);
                    used[i] = true;
                    break;
                }
            }
        }
        let mut routed = Routed {
            projects,
            ..Routed::default()
        };
        let heads = if routed.projects.is_empty() {
            self.symbol_projects(query, &mut routed)
        } else {
            Vec::new()
        };
        for (word, taken) in words.into_iter().zip(used) {
            if !taken {
                // "tokio::select" spends "tokio" on naming the project.
                let topic_part = heads.iter().find_map(|head: &String| {
                    word.strip_prefix(head.as_str())
                        .filter(|tail| tail.starts_with([':', '.']))
                });
                topic(topic_part.unwrap_or(word));
            }
        }
        routed
    }

    /// Rows holding every word of one of the identifiers, in row order.
    fn anchored_rows(&self, identifiers: &[String], ranges: &[(u32, u32)]) -> Vec<u32> {
        let mut anchored = Vec::new();
        for identifier in identifiers {
            let mut words = tokens(identifier).into_iter();
            let Some(first) = words.next() else {
                continue;
            };
            let mut rows: Vec<u32> = self
                .hits(first.as_bytes(), ranges)
                .map(|(row, _)| row)
                .collect();
            for word in words.filter(|word| !GENERIC.contains(&word.as_str())) {
                let held: Vec<u32> = self
                    .hits(word.as_bytes(), ranges)
                    .map(|(row, _)| row)
                    .collect();
                rows.retain(|row| held.binary_search(row).is_ok());
            }
            anchored.extend(rows);
        }
        anchored.sort_unstable();
        anchored
    }

    /// Rows holding `term` inside the ranges, and whether the title holds it.
    fn hits<'a>(
        &'a self,
        term: &[u8],
        ranges: &'a [(u32, u32)],
    ) -> impl Iterator<Item = (u32, bool)> + 'a {
        // Postings and ranges are both row-ordered, so one cursor suffices.
        let mut next = 0;
        self.postings(term).filter_map(move |value| {
            let row = value >> 1;
            while ranges.get(next).is_some_and(|&(_, end)| row >= end) {
                next += 1;
            }
            ranges
                .get(next)
                .is_some_and(|&(start, _)| row >= start)
                .then_some((row, value & 1 != 0))
        })
    }

    fn abbreviated_titles(&self, term: &[u8], ranges: &[(u32, u32)]) -> Vec<u32> {
        for len in (3..term.len()).rev() {
            let rows: Vec<_> = self
                .hits(&term[..len], ranges)
                .filter(|&(row, title)| {
                    title && self.row_flags[row as usize] & (TOKEN_MASK | JAPANESE) == 1
                })
                .map(|(row, _)| row)
                .take(MAX_RESULTS)
                .collect();
            if !rows.is_empty() {
                return rows;
            }
        }
        Vec::new()
    }

    fn concept_hits(
        &self,
        term: &[u8],
        aliases: &[impl AsRef<str>],
        ranges: &[(u32, u32)],
        prefer_local: bool,
    ) -> Vec<(u32, bool)> {
        // Each mapped character occupies three bytes. Native titles use overlapping bigrams.
        let mut bigrams = term.windows(6).step_by(3);
        let mut hits = Vec::new();
        if let Some(first) = bigrams.next() {
            hits.extend(self.hits(first, ranges));
            for bigram in bigrams {
                if hits.is_empty() {
                    break;
                }
                let rows: Vec<u32> = self.postings(bigram).collect();
                hits.retain_mut(|(row, title)| {
                    let Ok(i) = rows.binary_search_by_key(row, |&value| value >> 1) else {
                        return false;
                    };
                    *title &= rows[i] & 1 != 0;
                    true
                });
            }
        }
        // A localized page can fully answer a single-concept Japanese query.
        if prefer_local
            && hits
                .iter()
                .any(|&(row, _)| self.row_flags[row as usize] & JAPANESE != 0)
        {
            return hits;
        }
        for alias in aliases {
            let alias = alias.as_ref();
            hits.extend(self.hits(alias.as_bytes(), ranges));
            // Wiki titles such as LearnConcurrency are indexed as a single word.
            if alias.len() >= 5 {
                let lesson = format!("learn{alias}");
                hits.extend(
                    self.hits(lesson.as_bytes(), ranges)
                        .filter(|&(_, title)| title),
                );
            }
        }
        hits.sort_unstable_by_key(|&(row, title)| (row, !title));
        hits.dedup_by_key(|(row, _)| *row);
        hits
    }

    fn entry_point(&self, projects: &FxHashSet<usize>, japanese: bool) -> Option<Row> {
        let (_, _, _, row) = projects
            .iter()
            .filter_map(|&id| {
                let [other, ja] = self.projects[id].entries;
                if japanese {
                    if let Some((depth, len, row)) = ja {
                        return Some((false, depth, len, row));
                    }
                }
                other.map(|(depth, len, row)| (japanese, depth, len, row))
            })
            .min_by_key(|&(fallback, depth, len, _)| (fallback, depth, len))?;
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        self.decode_block(
            row as usize / BLOCK_ROWS,
            self.row_end(row as usize),
            &mut block,
            &mut inflate,
        );
        Some(self.row(row as usize, &block))
    }

    /// Shallowest tutorial or guide page whose title names a tutorial.
    fn tutorial_entry(
        &self,
        projects: &FxHashSet<usize>,
        japanese: bool,
        reach: usize,
        guide: bool,
    ) -> Option<Row> {
        let mut ranges: Vec<_> = projects
            .iter()
            .map(|&id| (self.projects[id].start, self.projects[id].end))
            .collect();
        ranges.sort_unstable();
        let hits = if guide {
            self.hits(b"introduction", &ranges).collect()
        } else if japanese {
            let term = "チュートリアル";
            self.concept_hits(term.as_bytes(), &["tutorial"], &ranges, true)
        } else {
            self.hits(b"tutorial", &ranges).collect()
        };
        let mut rows: Vec<u32> = hits
            .into_iter()
            .filter(|&(row, title)| {
                let local = self.row_flags[row as usize] & JAPANESE != 0;
                title
                    && (if guide {
                        japanese == local
                    } else {
                        japanese || !local
                    })
            })
            .map(|(row, _)| row)
            .take(POOL)
            .collect();
        rows.sort_unstable();
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let mut best: Option<(bool, usize, usize, Row)> = None;
        for row in rows {
            let id = row as usize / BLOCK_ROWS;
            self.decode_block(id, self.row_end(row as usize), &mut block, &mut inflate);
            let found = self.row(row as usize, &block);
            if page_kind_bias(&found.url, "", true, false, false) <= 0.0
                || path_depth(&found.url) > reach
            {
                continue;
            }
            let local = self.row_flags[row as usize] & JAPANESE != 0;
            let key = (!local, path_depth(&found.url), found.url.len());
            if best.as_ref().is_none_or(|b| key < (b.0, b.1, b.2)) {
                best = Some((key.0, key.1, key.2, found));
            }
        }
        best.map(|b| b.3)
    }

    /// In a multi-product catalog group (e.g. HashiCorp), prefer the landing
    /// page whose last path segment matches the project named in the query.
    fn named_entry(&self, projects: &FxHashSet<usize>, lower: &str, japanese: bool) -> Option<Row> {
        let mut ranges: Vec<_> = projects
            .iter()
            .map(|&id| (self.projects[id].start, self.projects[id].end))
            .collect();
        ranges.sort_unstable();
        let query_words: Vec<String> = tokens(lower)
            .into_iter()
            .filter(|w| w.len() >= 3 && !GENERIC.contains(&w.as_str()))
            .collect();
        if query_words.is_empty() {
            return None;
        }
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let mut best: Option<(bool, usize, usize, Row)> = None;
        for word in &query_words {
            let suffix = format!("/{word}");
            let rows: Vec<u32> = self
                .hits(word.as_bytes(), &ranges)
                .filter(|&(row, title)| {
                    title && (japanese || self.row_flags[row as usize] & JAPANESE == 0)
                })
                .map(|(row, _)| row)
                .take(POOL)
                .collect();
            for row in rows {
                let id = row as usize / BLOCK_ROWS;
                self.decode_block(id, self.row_end(row as usize), &mut block, &mut inflate);
                let found = self.row(row as usize, &block);
                let trimmed = found
                    .url
                    .trim_end_matches("index.html")
                    .trim_end_matches("index.htm")
                    .trim_end_matches('/');
                if !trimmed.to_ascii_lowercase().ends_with(&suffix) {
                    continue;
                }
                let local = self.row_flags[row as usize] & JAPANESE != 0;
                let key = (!local, path_depth(&found.url), found.url.len());
                if best.as_ref().is_none_or(|b| key < (b.0, b.1, b.2)) {
                    best = Some((key.0, key.1, key.2, found));
                }
            }
        }
        best.map(|b| b.3)
    }

    #[cfg(test)]
    fn search(&self, query: &str) -> Vec<Row> {
        self.search_filtered(query, &[], &[])
    }

    fn search_filtered(&self, query: &str, include: &[String], exclude: &[String]) -> Vec<Row> {
        let cjk = query.chars().any(is_cjk);
        let japanese = is_japanese_script(query);
        let lower = query.to_lowercase();
        let mut scratch = Tokens::default();
        let Routed {
            projects,
            identifiers,
        } = self.route(query, &lower, cjk, |word| {
            if cjk {
                query_tokens_into(word, &mut scratch);
            } else {
                tokens_into(word, &mut scratch);
            }
        });
        if projects.is_empty() {
            return Vec::new();
        }
        let wants_tutorial = TUTORIAL_WORDS.iter().any(|word| lower.contains(word));
        let wants_off_topic = OFF_TOPIC_WORDS.iter().any(|word| lower.contains(word));
        let wants_glossary = GLOSSARY_WORDS.iter().any(|word| lower.contains(word));
        let mut seen: FxHashSet<&[u8]> = FxHashSet::default();
        let terms: Vec<_> = scratch
            .iter()
            .map(|(_, word)| word)
            .filter(|word| !GENERIC.iter().any(|g| g.as_bytes() == *word) && seen.insert(*word))
            .collect();
        if terms.is_empty() {
            // Only "<project> documentation" asks for the entry point.
            let wanted = tokens(&lower)
                .iter()
                .any(|word| DOCUMENTATION_ASCII.contains(&word.as_str()))
                || DOCUMENTATION_CJK.iter().any(|word| lower.contains(word));
            return if wanted {
                let entry = self.entry_point(&projects, japanese);
                // A tutorial counts as an entry point only near the project's own.
                let reach = entry
                    .as_ref()
                    .map_or(usize::MAX, |e| path_depth(&e.url) + 1);
                let tutorial = if wants_tutorial {
                    let guide = lower.contains("guide")
                        || lower.contains("가이드")
                        || lower.contains("ガイド");
                    guide
                        .then(|| self.tutorial_entry(&projects, japanese, reach, true))
                        .flatten()
                        .or_else(|| self.tutorial_entry(&projects, japanese, reach, false))
                } else {
                    None
                };
                let named = if wants_tutorial {
                    None
                } else {
                    self.named_entry(&projects, &lower, japanese)
                };
                tutorial
                    .into_iter()
                    .chain(named)
                    .chain(entry)
                    .find(|row| crate::results::domain_allowed(&row.url, include, exclude))
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
        }
        let mut ranges = Vec::with_capacity(projects.len());
        ranges.extend(projects.iter().map(|&id| {
            let p = &self.projects[id];
            (p.start, p.end)
        }));
        // Sorted ranges keep hit lists row-ordered for the merges below.
        ranges.sort_unstable();
        let size: u32 = ranges.iter().map(|(start, end)| end - start).sum();
        struct Contribution {
            row: u32,
            high_idf_title: bool,
            translatable: bool,
            score: f64,
        }
        // (row, share * weight) pairs in term order; one sorted pass per term
        // replaces the per-row HashMap, keeping the same addition order.
        let mut contributions: Vec<Contribution> = Vec::new();
        let mut total = 0.0;
        let mut translatable_total = 0.0;
        let mut has_translatable = false;
        let mut has_unhit_cjk = false;
        // Page names often join words: "create index" is sql-createindex.
        let mut joined: Vec<Vec<(u32, bool)>> = Vec::with_capacity(terms.len().saturating_sub(1));
        let mut joined_word = Vec::new();
        for pair in terms.windows(2) {
            joined_word.clear();
            joined_word.extend_from_slice(pair[0]);
            joined_word.extend_from_slice(pair[1]);
            joined.push(self.hits(&joined_word, &ranges).collect());
        }
        let mut merged: Vec<(u32, bool)> = Vec::new();
        for (position, term) in terms.iter().enumerate() {
            let first = position.saturating_sub(1);
            let pairs = &joined[first..(position + 1).min(joined.len())];
            let concept = cjk && !term.is_ascii() && aliases(term).is_some();
            let mut hits = if concept && let Some(equivalents) = aliases(term) {
                self.concept_hits(term, equivalents, &ranges, japanese && terms.len() == 1)
            } else {
                self.hits(term, &ranges).collect()
            };
            // Later pairs override earlier ones, which override the term hits.
            for pair in pairs.iter().filter(|pair| !pair.is_empty()) {
                override_merge(&hits, pair, &mut merged);
                std::mem::swap(&mut hits, &mut merged);
            }
            let is_translatable = term.is_ascii() || concept;
            if is_translatable {
                has_translatable = true;
            }
            if cjk
                && !term.is_ascii()
                && hits
                    .iter()
                    .all(|&(row, _)| self.row_flags[row as usize] & JAPANESE != 0)
            {
                has_unhit_cjk = true;
            }
            // A word the project never uses says little about which page is meant.
            let weight = if hits.is_empty() {
                1.0
            } else {
                (1.0 + f64::from(size) / hits.len() as f64).ln()
            };
            // "list methods" is about lists: the soft word only adds to pages that have it.
            let soft = terms.len() > 1
                && (SOFT_TERMS.contains(term)
                    || (terms.len() > 2 && ["設定", "설정"].iter().any(|w| w.as_bytes() == *term)));
            let weight = if soft { weight * 0.15 } else { weight };
            if !soft {
                total += weight;
                if is_translatable {
                    translatable_total += weight;
                }
            }
            let high_idf = !soft && weight >= HIGH_IDF_WEIGHT;
            contributions.reserve(hits.len());
            for &(row, in_title) in &hits {
                let share = if in_title { 1.0 } else { KEYWORD_WEIGHT };
                contributions.push(Contribution {
                    row,
                    high_idf_title: in_title && high_idf,
                    translatable: is_translatable && !soft,
                    score: share * weight,
                });
            }
        }
        let mut heading = Tokens::default();
        tokens_into(query, &mut heading);
        let heading_terms: Vec<Vec<u32>> = heading
            .iter()
            .filter(|(_, word)| {
                let word = std::str::from_utf8(word).expect("tokenized text");
                !GENERIC.contains(&word)
            })
            .map(|(_, word)| self.postings(word).collect())
            .collect();
        // Stable sort keeps each row's contributions in term order, so the
        // running sum matches the previous per-row accumulation exactly.
        contributions.sort_by_key(|c| c.row);
        // Extra words around a bare identifier must not hide its own page.
        let anchored = self.anchored_rows(&identifiers, &ranges);
        // Allow matched concept/ASCII terms to clear coverage despite unhit CJK prose bigrams.
        let prose_cjk = cjk && terms.len() >= 5 && has_translatable && has_unhit_cjk;
        let mut candidates: Vec<(f64, u32)> = Vec::new();
        let mut i = 0;
        while i < contributions.len() {
            let row = contributions[i].row;
            let mut score = contributions[i].score;
            let mut matched_terms = 1usize;
            let mut translatable_score = if contributions[i].translatable {
                contributions[i].score
            } else {
                0.0
            };
            let mut translatable_hits = usize::from(contributions[i].translatable);
            let mut high_idf_title = contributions[i].high_idf_title;
            i += 1;
            while i < contributions.len() && contributions[i].row == row {
                score += contributions[i].score;
                matched_terms += 1;
                if contributions[i].translatable {
                    translatable_score += contributions[i].score;
                    translatable_hits += 1;
                }
                high_idf_title |= contributions[i].high_idf_title;
                i += 1;
            }
            let coverage = score / total;
            let eff_coverage = if prose_cjk && translatable_total > 0.0 && translatable_hits >= 2 {
                coverage.max(translatable_score / translatable_total)
            } else {
                coverage
            };
            let min_coverage = if prose_cjk && (matched_terms >= 2 || high_idf_title) {
                CJK_PROSE_MIN_COVERAGE
            } else {
                MIN_COVERAGE
            };
            let flags = self.row_flags[row as usize];
            if (eff_coverage < min_coverage && anchored.binary_search(&row).is_err())
                || (!japanese && flags & JAPANESE != 0)
            {
                continue;
            }
            let precision = terms.len() as f64 / (flags & TOKEN_MASK).max(1) as f64;
            // Two extra title bigrams can cost a translation 0.20 in precision.
            let local = if flags & JAPANESE != 0 { 0.21 } else { 0.0 };
            let named = heading_terms
                .iter()
                .all(|rows| rows.binary_search(&((row << 1) | 1)).is_ok());
            let exact = if named { 0.1 } else { 0.0 };
            // Reward multi-concept agreement on long CJK prose over short single-term titles.
            let coord = if prose_cjk && translatable_hits >= 2 {
                0.08 * (translatable_hits.min(5) as f64)
            } else {
                0.0
            };
            candidates.push((
                eff_coverage + 0.3 * precision.min(1.0) + local + exact + coord,
                row,
            ));
        }
        // Only ties at the cutoff need URLs to decide which rows survive.
        if candidates.len() > POOL {
            let cutoff = candidates
                .select_nth_unstable_by(POOL - 1, |a, b| b.0.total_cmp(&a.0))
                .1
                .0;
            candidates.retain(|&(score, _)| score >= cutoff);
        }
        candidates.sort_unstable_by_key(|&(_, row)| row);
        // Inflate each touched block once, and only up to its furthest needed row.
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for &(_, row) in &candidates {
            let id = row as usize / BLOCK_ROWS;
            let end = self.row_end(row as usize);
            match groups.last_mut() {
                Some((block, until)) if *block == id => *until = (*until).max(end),
                _ => groups.push((id, end)),
            }
        }
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let mut current = usize::MAX;
        let mut group = 0;
        let mut ranked = Vec::with_capacity(candidates.len());
        for (score, row) in candidates {
            let id = row as usize / BLOCK_ROWS;
            if groups[group].0 != id {
                group += 1;
            }
            if current != group {
                self.decode_block(id, groups[group].1, &mut block, &mut inflate);
                current = group;
            }
            let row = self.row(row as usize, &block);
            ranked.push((
                score
                    + page_kind_bias(
                        &row.url,
                        &lower,
                        wants_tutorial,
                        wants_off_topic,
                        wants_glossary,
                    ),
                row,
            ));
        }
        // Stemming indexes "Vectors" as "vector". Check literal titles when no
        // decoded hit matches the single topic literally in its title.
        if let [term] = terms.as_slice()
            && !cjk
            && (5..=32).contains(&term.len())
            && term.is_ascii()
            && !ranked.iter().any(|(_, row)| {
                row.title
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|word| word.as_bytes().eq_ignore_ascii_case(term))
            })
        {
            for row in self.abbreviated_titles(term, &ranges) {
                if contributions.iter().any(|c| c.row == row) {
                    continue;
                }
                let row = row as usize;
                self.decode_block(
                    row / BLOCK_ROWS,
                    self.row_end(row),
                    &mut block,
                    &mut inflate,
                );
                let found = self.row(row, &block);
                let score = 0.85
                    + page_kind_bias(
                        &found.url,
                        &lower,
                        wants_tutorial,
                        wants_off_topic,
                        wants_glossary,
                    );
                ranked.push((score, found));
            }
        }
        ranked.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then(a.1.url.len().cmp(&b.1.url.len()))
                .then(a.1.url.cmp(&b.1.url))
        });
        // Give downstream semantic rerankers more candidates on long CJK prose queries.
        let limit = if prose_cjk { 8 } else { MAX_RESULTS };
        ranked.retain(|(_, row)| crate::results::domain_allowed(&row.url, include, exclude));
        ranked.truncate(limit);
        ranked.into_iter().map(|(_, row)| row).collect()
    }
}

/// The built-in documentation catalog.
pub struct DocCatalog {
    meta: EngineMeta,
}

impl DocCatalog {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            meta: EngineMeta::from_config(config, DEFAULTS),
        }))
    }
}

fn is_applicable_in(loaded: Option<&Option<Catalog>>, query: &Query) -> bool {
    // Keep uninitialized catalogs off async workers; they enter spawn_blocking instead.
    let Some(loaded) = loaded else {
        return true;
    };
    loaded.as_ref().is_some_and(|catalog| {
        let text = query.query_text();
        let lower = text.to_lowercase();
        !catalog
            .route(&text, &lower, text.chars().any(is_cjk), |_| {})
            .projects
            .is_empty()
    })
}

impl Engine for DocCatalog {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Err(EngineError::Message(
            "doc_catalog is an offline engine".into(),
        ))
    }

    fn parse(
        &self,
        _response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        Ok(Vec::new())
    }

    fn is_applicable(&self, query: &Query) -> bool {
        is_applicable_in(LOADED.get(), query)
    }

    fn is_offline(&self) -> bool {
        true
    }

    fn search_offline(&self, query: &Query, _pageno: u32) -> Result<Vec<EngineItem>, EngineError> {
        lookup(&query.query_text(), &[], &[])
    }
}

pub(crate) fn lookup(
    text: &str,
    include: &[String],
    exclude: &[String],
) -> Result<Vec<EngineItem>, EngineError> {
    let catalog = catalog()
        .ok_or_else(|| EngineError::Message("documentation catalog is unreadable".into()))?;
    Ok(catalog
        .search_filtered(text, include, exclude)
        .into_iter()
        .map(|row| {
            let snippet = catalog.snippet(&row);
            ResultBuilder::new(row.url, row.title)
                .content(snippet)
                .build()
        })
        .collect())
}

/// URL-to-row index of the loaded catalog, decoded once on first lookup.
static URL_ROWS: OnceLock<FxHashMap<Box<str>, u32>> = OnceLock::new();

/// Decodes every row once so exact URL lookups are O(1) afterwards.
fn url_rows() -> Option<&'static FxHashMap<Box<str>, u32>> {
    let catalog = catalog()?;
    Some(URL_ROWS.get_or_init(|| {
        let mut rows = FxHashMap::default();
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let blocks = catalog.block_starts.len() - 1;
        for id in 0..blocks {
            catalog.decode_block(id, usize::MAX, &mut block, &mut inflate);
            let end = catalog.row_flags.len().min((id + 1) * BLOCK_ROWS);
            for row in id * BLOCK_ROWS..end {
                let decoded = catalog.row(row, &block);
                rows.insert(decoded.url.into(), row as u32);
            }
        }
        rows
    }))
}

/// Whether the catalog URL index is already decoded in memory.
pub fn is_url_index_warm() -> bool {
    URL_ROWS.get().is_some()
}

/// Whether the loaded catalog holds an exact row for [url].
pub fn contains_url(url: &str) -> bool {
    url_rows().is_some_and(|rows| rows.contains_key(url))
}

/// Builds the catalog and its URL index once, off any async worker thread,
/// so the first dense catalog hit never decodes every gzip row inline.
pub fn warm() {
    if catalog().is_some() {
        let _ = url_rows();
    }
}

/// Title and project label of an exact catalog URL, for dense retrieval hits.
pub fn lookup_by_url(url: &str) -> Option<(String, String)> {
    let catalog = catalog()?;
    let &row = url_rows()?.get(url)?;
    let mut block = Vec::new();
    let mut inflate = flate2::Decompress::new(true);
    let row = row as usize;
    catalog.decode_block(
        row / BLOCK_ROWS,
        catalog.row_end(row),
        &mut block,
        &mut inflate,
    );
    let decoded = catalog.row(row, &block);
    let label = catalog.project_label(&decoded).to_string();
    Some((decoded.title, label))
}

/// Canonical documentation hosts of the cataloged projects the query names.
///
/// Empty when the query names no cataloged project, so callers can gate
/// programming-doc hits away from general non-tech queries.
pub fn matching_project_hosts(query: &str) -> Vec<String> {
    let Some(catalog) = catalog() else {
        return Vec::new();
    };
    let lower = query.to_lowercase();
    let routed = catalog.route(query, &lower, query.chars().any(is_cjk), |_| {});
    let mut hosts: Vec<String> = routed
        .projects
        .iter()
        .flat_map(|&id| catalog.projects[id].hosts.iter())
        .map(|host| host.to_string())
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
acme,acme db\ten\thttps://docs.acme.test/window-functions.html\tWindow Functions
acme,acme db\ten\thttps://docs.acme.test/json.html\tJSON Functions and Operators
acme,acme db\tja\thttps://docs.acme.test/ja/window.html\tウィンドウ関数
acme,acme db\ten\thttps://docs.acme.test/sql-createindex.html\tsql createindex
other\ten\thttps://other.test/docs/json\tjson
";

    fn urls(query: &str) -> Vec<String> {
        index(|| SAMPLE.as_bytes())
            .unwrap()
            .search(query)
            .into_iter()
            .map(|row| row.url)
            .collect()
    }

    #[test]
    fn finds_the_page_inside_the_named_project() {
        assert_eq!(
            urls("acme db json function documentation"),
            ["https://docs.acme.test/json.html"]
        );
        assert_eq!(
            urls("acme window functions")[0],
            "https://docs.acme.test/window-functions.html"
        );
    }

    #[test]
    fn stays_silent_without_a_project_or_a_topic() {
        assert!(urls("json functions").is_empty());
        assert!(urls("acme").is_empty());
        assert!(urls("acme quarterly revenue").is_empty());
    }

    #[test]
    fn joined_words_and_entry_points_are_found() {
        assert_eq!(
            urls("acme create index")[0],
            "https://docs.acme.test/sql-createindex.html"
        );
        assert_eq!(
            urls("acme documentation"),
            ["https://docs.acme.test/json.html"]
        );
    }

    #[test]
    fn japanese_pages_answer_japanese_queries_only() {
        assert_eq!(
            urls("acme ウィンドウ関数 使い方"),
            ["https://docs.acme.test/ja/window.html"]
        );
        assert!(
            !urls("acme window functions")
                .iter()
                .any(|url| url.contains("/ja/"))
        );
    }

    #[test]
    fn japanese_titles_can_be_longer_than_the_english_topic() {
        let sample = "\
acme\ten\thttps://acme.test/json\tJSON
acme\tja\thttps://acme.test/ja/json\tJSON 入門編
acme\ten\thttps://acme.test/broadcast\tBroadcasting
acme\ten\thttps://acme.test/querysets\tQuerySets
";
        let catalog = index(|| sample.as_bytes()).unwrap();
        let rows = catalog.search("acme json 日本語");
        let titles: Vec<_> = rows.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(titles, ["JSON 入門編", "JSON"]);
        for (query, title) in [
            ("acme ブロードキャスト", "Broadcasting"),
            ("acme 브로드캐스팅", "Broadcasting"),
            ("acme クエリセット", "QuerySets"),
            ("acme 쿼리셋", "QuerySets"),
        ] {
            assert_eq!(catalog.search(query)[0].title, title, "{query}");
        }
    }

    const ENGLISH: &str = "\
acme\ten\thttps://acme.test/\tHome
acme\ten\thttps://acme.test/ownership\tOwnership and Borrowing
acme\ten\thttps://acme.test/asynchronous\tAsynchronous Runtime
acme\ten\thttps://acme.test/configuration\tConfiguration
acme\ten\thttps://acme.test/tutorial\tTutorial
acme\ten\thttps://acme.test/arrays\tArray Indexing
acme\ten\thttps://acme.test/promises\tPromises
acme\ten\thttps://acme.test/types\tTypes
acme\ten\thttps://acme.test/enum\tEnums
acme\ten\thttps://acme.test/borrow\tBorrow
acme\ten\thttps://acme.test/hooks\tHooks
";

    #[test]
    fn bridges_japanese_and_korean_topics_to_english() {
        let catalog = index(|| ENGLISH.as_bytes()).unwrap();
        for (query, title) in [
            ("acme 所有権 借用", "Ownership and Borrowing"),
            ("acme 非同期 ランタイム", "Asynchronous Runtime"),
            ("acme.toml 設定", "Configuration"),
            ("acme 소유권 빌림", "Ownership and Borrowing"),
            ("acme 튜토리얼 문서", "Tutorial"),
            ("acme 배열 인덱싱", "Array Indexing"),
            ("acme 所有権と借用の概要", "Ownership and Borrowing"),
            ("acmeの所有権と借用", "Ownership and Borrowing"),
            ("acme 비동기런타임 사용법", "Asynchronous Runtime"),
            ("acme チュートリアル 一覧", "Tutorial"),
            ("acme 型", "Types"),
            ("acme 훅", "Hooks"),
        ] {
            let rows = catalog.search(query);
            assert_eq!(
                rows.first().map(|r| r.title.as_str()),
                Some(title),
                "{query}"
            );
        }
        assert_eq!(
            catalog.search("acme 非同期処理"),
            catalog.search("acme promise")
        );
        assert_eq!(catalog.search("acme 列挙型"), catalog.search("acme enum"));
    }

    #[test]
    fn shared_concepts_find_official_pages_in_the_built_in_catalog() {
        for (query, path) in [
            ("Rust トレイト ジェネリクス", "/book/ch10-00-generics.html"),
            ("Rust 트레이트 제네릭", "/book/ch10-00-generics.html"),
            ("Go 言語 並行処理 goroutine", "/wiki/LearnConcurrency"),
            ("Go 동시성", "/wiki/LearnConcurrency"),
            ("FastAPI 依存性注入 ドキュメント", "/tutorial/dependencies/"),
            ("FastAPI 의존성 문서", "/tutorial/dependencies/"),
            (
                "Docker Compose ネットワーク 設定",
                "/compose/how-tos/networking/",
            ),
            (
                "Docker Compose 네트워크 설정",
                "/compose/how-tos/networking/",
            ),
        ] {
            let urls = catalog_urls(query);
            assert!(
                urls.first().is_some_and(|url| url.ends_with(path)),
                "{query}: {urls:?}"
            );
        }
    }

    #[test]
    fn localized_queries_keep_native_matches_and_korean_prefers_english() {
        let sample = "\
rust\ten\thttps://docs.test/en\tOwnership
rust\tja\thttps://docs.test/ja\t所有権 Ownership
rust\tja\thttps://docs.test/other\t所有物
";
        let catalog = index(|| sample.as_bytes()).unwrap();
        assert_eq!(
            catalog.search("러스트 소유권"),
            catalog.search("rust ownership")
        );
        let rows = catalog.search("rust 所有権");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "所有権 Ownership");
    }

    #[test]
    fn concepts_are_sorted_and_aliases_match_index_tokens() {
        assert!(CJK_TERMS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for (source, equivalents) in CONCEPT_INDEX.iter() {
            let mut tokens = Tokens::default();
            query_tokens_into(source, &mut tokens);
            assert!(tokens.iter().map(|(_, t)| t).eq([source.as_bytes()]));
            for alias in equivalents {
                assert_eq!(super::tokens(alias), [alias.as_str()]);
            }
        }
    }

    #[test]
    fn alias_hits_count_once_and_prefer_titles() {
        let sample = "\
acme\ten\thttps://acme.test/a\tConfiguration\tconfig
acme\ten\thttps://acme.test/b\tConfig\tconfiguration
acme\ten\thttps://acme.test/c\tOptions\tconfig configuration
acme\ten\thttps://acme.test/d\tConfig Configuration
acme\ten\thttps://acme.test/e\tSettings\t設定
";
        let catalog = index(|| sample.as_bytes()).unwrap();
        let rows = catalog.search("acme 設定");
        let titles: Vec<_> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Configuration",
                "Config",
                "Config Configuration",
                "Options",
                "Settings"
            ]
        );
    }

    #[test]
    fn filenames_fall_back_only_for_known_extensions_and_missing_names() {
        let sample = format!("{ENGLISH}acme.ini\ten\thttps://ini.test/\tConfig\n");
        let catalog = index(|| sample.as_bytes()).unwrap();
        for extension in ["toml", "json", "yaml", "yml", "cfg", "conf"] {
            assert_eq!(
                catalog.search(&format!("ACME.{extension} 설정")),
                catalog.search("acme configuration")
            );
        }
        assert_eq!(catalog.search("acme.ini 設定")[0].url, "https://ini.test/");
        assert!(catalog.search("acme.xml 設定").is_empty());
        assert!(catalog.search("acme.toml").is_empty());
    }

    #[test]
    fn english_queries_keep_literal_tokens_and_order() {
        let catalog = index(|| ENGLISH.as_bytes()).unwrap();
        for (query, expected) in [
            ("acme borrow", "Borrow"),
            ("acme borrowing", "Ownership and Borrowing"),
            ("acme hooks hook", "Hooks"),
            ("acme tutorial", "Home"),
        ] {
            let rows = catalog.search(query);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].title, expected, "{query}");
        }
        assert!(catalog.search("acme config").is_empty());
        assert!(catalog.search("acme async").is_empty());
    }

    #[test]
    fn matches_uncompressed_search_results() {
        let extra = "\
acme,acme db\ten\thttps://docs.acme.test/z.html\tHooks\thooks hooks
acme,acme db\ten\thttps://docs.acme.test/a.html\tHooks
acme,acme db\ten\thttps://docs.acme.test/long.html\tHooks
acme,acme db\ten\thttps://docs.acme.test/b.html\tEvent handlers\thook hook
acme,acme db\ten\thttps://docs.acme.test/c.html\tHooks hooks
acme,acme db\ten\thttps://docs.acme.test/d.html\tHook options
acme,acme db\ten\thttps://docs.acme.test/e.html\tAcme hooks
acme,acme db\tja\thttps://docs.acme.test/ja/index.html\t入門\t関数
";
        let text = SAMPLE.replace("other\t", &format!("{extra}other\t"));
        let catalog = index(|| text.as_bytes()).unwrap();
        let rows: Vec<_> = text
            .lines()
            .map(|line| {
                let mut fields = line.split('\t').skip(2);
                (fields.next().unwrap(), fields.next().unwrap())
            })
            .collect();
        // Ordered row numbers captured from the uncompressed index.
        let cases: &[(&str, &[usize])] = &[
            ("acme hooks", &[5, 4, 6, 10, 8]),
            ("acme db json functions", &[1]),
            ("acme create index", &[3]),
            ("acme ウィンドウ関数 使い方", &[2]),
            ("acme 関数", &[2, 11]),
            ("acme documentation", &[4]),
            ("acme 日本語", &[11]),
            ("other 日本語", &[12]),
            ("acme hook options", &[9]),
            ("acme event", &[7]),
            ("acme window functions", &[0]),
        ];
        for &(query, expected) in cases {
            let result = catalog.search(query);
            let actual: Vec<_> = result
                .iter()
                .map(|r| (r.url.as_str(), r.title.as_str()))
                .collect();
            assert_eq!(
                actual,
                expected.iter().map(|&i| rows[i]).collect::<Vec<_>>(),
                "{query}"
            );
        }
    }

    #[test]
    fn token_boundaries_and_inflections_are_preserved() {
        assert_eq!(
            tokens("HOOKS CSS status basis class 日ABC日本語한글 ΟΣ"),
            [
                "hook", "css", "status", "basis", "class", "abc", "日本", "本語", "語한", "한글",
                "ος"
            ]
        );
    }

    fn catalog_urls(query: &str) -> Vec<String> {
        let catalog = catalog().expect("catalog");
        catalog.search(query).into_iter().map(|r| r.url).collect()
    }

    #[test]
    fn vector_finds_the_standard_module_after_the_book_chapter() {
        let urls = catalog_urls("rust vector documentation");
        assert!(urls[0].ends_with("/book/ch08-01-vectors.html"));
        assert!(
            urls.iter()
                .take(3)
                .any(|url| url == "https://doc.rust-lang.org/std/vec/index.html")
        );
    }

    #[test]
    fn abbreviations_require_project_titles_and_yield_to_literal_hits() {
        let sample = "\
acme	en	https://acme.test/vec	Vec
acme	en	https://acme.test/keyword	Other	vec
acme	en	https://acme.test/short	Fo
other	en	https://other.test/vector	Vector operations
other	en	https://other.test/vec	Vec
";
        let catalog = index(|| sample.as_bytes()).unwrap();
        let rows = catalog.search("acme vector");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].url, "https://acme.test/vec");
        assert!(catalog.search("acme vect").is_empty());
        assert!(catalog.search("acme foobar").is_empty());
        let rows = catalog.search("other vector");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Vector operations");
    }

    #[test]
    fn list_methods_prefer_tutorial_pages_over_faq_and_c_api() {
        let urls = catalog_urls("python list methods documentation");
        let position = |url: &str| urls.iter().position(|u| u == url);
        assert_eq!(
            urls[0],
            "https://docs.python.org/3/tutorial/datastructures.html"
        );
        for (i, url) in urls.iter().enumerate() {
            if url.contains("/faq/") || url.contains("/c-api/") {
                assert!(
                    i > position("https://docs.python.org/3/tutorial/datastructures.html").unwrap()
                );
            }
        }
    }

    #[test]
    fn beginner_queries_lift_the_tutorial_over_faq_index() {
        for query in ["python 入門 公式", "python チュートリアル"] {
            assert_eq!(
                catalog_urls(query)[0],
                "https://docs.python.org/ja/3/tutorial/index.html",
                "{query}"
            );
        }
        assert_eq!(
            catalog_urls("python tutorial")[0],
            "https://docs.python.org/3/tutorial/index.html"
        );
    }

    #[test]
    fn explicit_faq_queries_still_rank_faq_pages() {
        let urls = catalog_urls("python faq");
        assert!(urls.iter().filter(|u| u.contains("/faq/")).count() >= 4);
        assert!(
            catalog_urls("python unittest mock")
                .iter()
                .all(|u| u.contains("unittest.mock"))
        );
    }

    #[test]
    fn other_projects_keep_their_documented_pages() {
        assert!(
            catalog_urls("rust vec methods")[0].starts_with("https://doc.rust-lang.org/std/vec/")
        );
        assert_eq!(
            catalog_urls("django queries")[0],
            "https://docs.djangoproject.com/en/6.1/topics/db/queries/"
        );
        assert!(catalog_urls("kubernetes pods")[0].contains("/pod-v1/"));
        assert_eq!(
            catalog_urls("django tutorial"),
            ["https://www.djangoproject.com/start/"]
        );
    }

    #[test]
    fn page_kind_bias_is_neutral_without_a_matching_directory() {
        assert_eq!(
            page_kind_bias("https://a.test/docs/x.html", "", true, false, false),
            0.0
        );
        assert!(page_kind_bias("https://a.test/faq/x.html", "", false, false, false) < 0.0);
        assert_eq!(
            page_kind_bias("https://a.test/faq/x.html", "", false, true, false),
            0.0
        );
        assert!(page_kind_bias("https://a.test/Glossary/Flexbox", "", false, false, false) < 0.0);
        assert_eq!(
            page_kind_bias("https://a.test/Glossary/Flexbox", "", false, false, true),
            0.0
        );
        assert!(page_kind_bias("https://a.test/guide/x.html", "", true, false, false) > 0.0);
        // Docker AI and Laravel side-product docs demote unless requested by word.
        assert!(
            page_kind_bias(
                "https://docs.docker.com/ai/mcp/",
                "docker container networking",
                false,
                false,
                false
            ) < 0.0
        );
        assert_eq!(
            page_kind_bias(
                "https://docs.docker.com/ai/mcp/",
                "docker ai mcp server",
                false,
                false,
                false
            ),
            0.0
        );
        assert!(
            page_kind_bias(
                "https://laravel.com/cloud/docs/deploy",
                "laravel eloquent",
                false,
                false,
                false
            ) < 0.0
        );
        assert_eq!(
            page_kind_bias(
                "https://laravel.com/cloud/docs/deploy",
                "laravel cloud deploy",
                false,
                false,
                false
            ),
            0.0
        );
    }

    #[test]
    fn built_in_catalog_loads() {
        let catalog = catalog().expect("catalog");
        assert!(catalog.row_flags.len() > 100_000);
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let reader = BufReader::new(flate2::read::GzDecoder::new(CATALOG));
        let count = read_rows(reader, |id, original| {
            let i = id as usize;
            if i % BLOCK_ROWS == 0 {
                catalog.decode_block(i / BLOCK_ROWS, usize::MAX, &mut block, &mut inflate);
            }
            let row = catalog.row(i, &block);
            assert_eq!(row.url, original.url);
            assert_eq!(row.title, original.title);
            assert_eq!(
                (catalog.row_flags[i] & TOKEN_MASK) as usize,
                original.title_count
            );
            assert!(is_valid_catalog_url(&row.url) && url::Url::parse(&row.url).is_ok());
            assert!(!row.title.is_empty());
            if matches!(
                host_of(&row.url),
                "docs.pytorch.org"
                    | "docs.pytest.org"
                    | "scikit-learn.org"
                    | "flask.palletsprojects.com"
            ) {
                assert!(
                    !row.url.contains('?') && !row.url.contains('#'),
                    "unexpected query/fragment in Sphinx catalog url: {}",
                    row.url
                );
                assert!(
                    !row.url.contains("genindex") && !row.url.contains("py-modindex"),
                    "unexpected index page in Sphinx catalog url: {}",
                    row.url
                );
                assert_ne!(
                    row.title.trim().to_ascii_lowercase(),
                    "<no title>",
                    "unexpected placeholder title in Sphinx catalog url: {}",
                    row.url
                );
            }
            // Partial inflation up to a row end must yield the same row.
            if i % 997 == 0 {
                let mut partial = Vec::new();
                let mut inflate = flate2::Decompress::new(true);
                catalog.decode_block(
                    i / BLOCK_ROWS,
                    catalog.row_end(i),
                    &mut partial,
                    &mut inflate,
                );
                let pr = catalog.row(i, &partial);
                assert_eq!(pr.url, row.url);
                assert_eq!(pr.title, row.title);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(count, catalog.row_flags.len());
    }

    #[test]
    fn joined_keyword_hits_do_not_downgrade_title_matches() {
        const DATA: &str = "\
acme\ten\thttps://docs.acme.test/ref/forms/models/\tModel forms\tmodelform
acme\ten\thttps://docs.acme.test/ref/other/\tOther page\tother
";
        let found: Vec<String> = index(|| DATA.as_bytes())
            .unwrap()
            .search("acme model forms validation")
            .into_iter()
            .map(|row| row.url)
            .collect();
        assert_eq!(found, ["https://docs.acme.test/ref/forms/models/"]);
    }

    #[test]
    fn introductory_guide_can_select_the_catalogs_introduction() {
        let urls = catalog_urls("vue 입문 가이드");
        assert!(!catalog_urls("vue 입문").is_empty());
        assert!(
            urls.iter().any(|url| url.contains("/guide/introduction")),
            "{urls:?}"
        );
    }

    #[test]
    fn korean_queries_do_not_select_japanese_pages() {
        let found = urls("acme 문서");
        assert_eq!(found, ["https://docs.acme.test/json.html"]);
        assert!(!is_japanese_script("python 문서"));
        assert!(is_japanese_script("python 入門"));
        let catalog = catalog().expect("catalog");
        for query in ["python 문서", "kubernetes 공식 문서"] {
            let results = catalog.search(query);
            assert!(!results.is_empty(), "expected English entry for {query:?}");
            assert!(
                results.iter().all(|row| !row.url.contains("/ja/")),
                "Korean query {query:?} returned Japanese pages"
            );
        }
    }

    #[test]
    fn bare_project_names_containing_doc_stay_silent() {
        const DATA: &str = "\
docker\ten\thttps://docs.docker.test/\tDocker Documentation
docker\ten\thttps://docs.docker.test/compose/\tDocker Compose
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        assert!(catalog.search("docker").is_empty());
        for query in ["docker docs", "docker documentation"] {
            let found: Vec<String> = catalog.search(query).into_iter().map(|r| r.url).collect();
            assert_eq!(found, ["https://docs.docker.test/"], "{query}");
        }
    }

    #[test]
    fn malformed_urls_are_skipped_during_indexing() {
        const DATA: &str = "\
acme\ten\thttps://acme.test/docs/{{ full_url }}\tTemplate Page
acme\ten\thttps://acme.test/<\tBroken Angle
acme\ten\tjavascript:alert(1)\tScript Link
acme\ten\thttps://acme.test/valid.html\tValid Page
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        assert_eq!(catalog.row_flags.len(), 1);
        assert!(!is_valid_catalog_url("https:///x"));
    }

    #[test]
    fn distinctive_identifiers_route_without_a_project_name() {
        const DATA: &str = "\
react\ten\thttps://react.test/reference/react/useEffect\tuseEffect\t
react\ten\thttps://react.test/reference/react/memo\tmemo\t
python\ten\thttps://py.test/3/library/asyncio.html\tasyncio — Asynchronous I/O\trepl
python\ten\thttps://py.test/3/library/asyncio-task.html\tCoroutines and tasks\tasyncio gather get_running_loop
python\ten\thttps://py.test/3/library/os.path.html\tos.path — Common pathname manipulations\tjoin
rust\ten\thttps://rs.test/std/fs/fn.read_to_string.html\tfs::read_to_string - fn read to string\t
rust\ten\thttps://rs.test/std/struct.HashMap.html\tHashMap<K, V> - struct HashMap\t
pandas\ten\thttps://pd.test/api/pandas.DataFrame.groupby.html\tpandas.DataFrame.groupby\t
tokio\ten\thttps://tk.test/tokio/macro.select.html\tselect - macro\t
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        for (query, url) in [
            (
                "useEffect cleanup",
                "https://react.test/reference/react/useEffect",
            ),
            (
                "useEffectの使い方",
                "https://react.test/reference/react/useEffect",
            ),
            (
                "asyncio.gather",
                "https://py.test/3/library/asyncio-task.html",
            ),
            (
                "get_running_loop()",
                "https://py.test/3/library/asyncio-task.html",
            ),
            ("os.path.join", "https://py.test/3/library/os.path.html"),
            (
                "std::fs::read_to_string",
                "https://rs.test/std/fs/fn.read_to_string.html",
            ),
            ("HashMap entry", "https://rs.test/std/struct.HashMap.html"),
            (
                "DataFrame.groupby",
                "https://pd.test/api/pandas.DataFrame.groupby.html",
            ),
            ("tokio::select", "https://tk.test/tokio/macro.select.html"),
            (
                "useEffect stale memo closure",
                "https://react.test/reference/react/useEffect",
            ),
        ] {
            let rows = catalog.search(query);
            assert_eq!(rows.first().map(|r| r.url.as_str()), Some(url), "{query}");
        }
    }

    #[test]
    fn plain_words_files_and_shared_names_do_not_route() {
        const DATA: &str = "\
react\ten\thttps://react.test/createElement\tcreateElement\t
python\ten\thttps://py.test/dom\tcreateElement and iPhone notes\tgather
acme\ten\thttps://acme.test/macOS\tmacOS setup\t
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        for query in [
            "createElement",
            "gather",
            "iPhone battery",
            "macOS setup",
            "setup.py install",
            "acme.example.com",
            "see https://react.test/createElement",
            "version 1.2.3",
        ] {
            assert!(catalog.search(query).is_empty(), "{query}");
        }
    }

    #[test]
    fn snippets_name_the_project_and_section() {
        const DATA: &str = "\
gnu,gnu make,make\ten\thttps://gnu.test/software/make/manual/html_node/Rules.html\tRules\t
python\ten\thttps://docs.python.org/3/\tPython documentation\t
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        let rows = catalog.search("make rules");
        // Only the last four path segments are kept.
        assert_eq!(
            catalog.snippet(&rows[0]),
            "make documentation: make › manual › html_node › Rules"
        );
        let rows = catalog.search("python documentation");
        assert_eq!(
            catalog.snippet(&rows[0]),
            "python documentation: Python documentation"
        );
    }

    #[test]
    fn postings_round_trip_through_varints() {
        let values = [0, 1, 127, 128, 300, 16_383, 16_384, 2_000_000, u32::MAX];
        let mut bytes = [0; 64];
        let (mut at, mut previous) = (0, 0);
        for &value in &values {
            let end = put_varint(&mut bytes, at, value - previous);
            assert_eq!((end - at) as u32, varint_len(value - previous));
            (at, previous) = (end, value);
        }
        let bytes = &bytes[..at];
        assert!(Postings { bytes, last: 0 }.eq(values));
    }

    #[test]
    fn built_in_catalog_stays_compact() {
        let catalog = catalog().expect("catalog");
        let heap = catalog.terms.capacity()
            + 4 * (catalog.term_starts.capacity() + catalog.posting_starts.capacity())
            + catalog.postings.len()
            + catalog.row_flags.capacity()
            + 2 * catalog.block_row_offsets.capacity()
            + 4 * catalog.block_starts.capacity()
            + catalog.blocks.len()
            + 4 * catalog.symbol_hashes.capacity()
            + 2 * catalog.symbol_groups.capacity();
        assert!(heap < 6_000_000, "catalog uses {heap} bytes");
        for (query, host) in [
            ("useEffect", "https://react.dev/"),
            ("asyncio.gather", "https://docs.python.org/3/"),
            ("std::fs::read_to_string", "https://doc.rust-lang.org/std/"),
        ] {
            let rows = catalog.search(query);
            assert!(
                rows.first().is_some_and(|row| row.url.starts_with(host)),
                "{query}: {rows:?}"
            );
        }
    }

    #[test]
    fn entry_point_skips_faq_assets_and_prefers_index_pages() {
        const DATA: &str = "\
acme\ten\thttps://docs.acme.test/docs/faq/\tFAQ\t
acme\ten\thttps://docs.acme.test/docs/current/gin.svg\tgin svg\t
acme\ten\thttps://docs.acme.test/docs/6.3/a01.htm\ta01\t
acme\ten\thttps://docs.acme.test/docs/current/index.html\tDocumentation\t
";
        let found: Vec<String> = index(|| DATA.as_bytes())
            .unwrap()
            .search("acme documentation")
            .into_iter()
            .map(|r| r.url)
            .collect();
        assert_eq!(found, ["https://docs.acme.test/docs/current/index.html"]);
    }

    #[test]
    fn entry_point_prefers_docs_landing_over_conf_marketing() {
        const DATA: &str = "\
nextjs\ten\thttps://nextjs.org/conf\tNext.js Conf\t
nextjs\ten\thttps://nextjs.org/docs\tDocs\t
";
        let found: Vec<String> = index(|| DATA.as_bytes())
            .unwrap()
            .search("nextjs official docs")
            .into_iter()
            .map(|r| r.url)
            .collect();
        assert_eq!(found, ["https://nextjs.org/docs"]);
    }

    #[test]
    fn postgresql_entry_point_avoids_faq_and_svg_assets() {
        let urls = catalog_urls("postgresql 日本語 ドキュメント");
        assert!(!urls.is_empty());
        assert!(
            !urls[0].contains("/faq/") && !urls[0].ends_with(".svg"),
            "unexpected entry point: {}",
            urls[0]
        );
    }

    #[test]
    fn terraform_entry_point_matches_terraform_not_hcp() {
        let urls = catalog_urls("terraform documentation");
        assert_eq!(
            urls.first().map(String::as_str),
            Some("https://developer.hashicorp.com/terraform")
        );
    }

    #[test]
    fn partial_inflate_decodes_multibyte_rows_cleanly() {
        let catalog = catalog().expect("catalog");
        let mut block = Vec::new();
        let mut inflate = flate2::Decompress::new(true);
        let mut checked = 0usize;
        for row in 0..catalog.row_flags.len().min(2_048) {
            let is_multibyte = catalog.row_flags[row] & JAPANESE != 0;
            if row % 64 != 0 && !is_multibyte {
                continue;
            }
            let id = row / BLOCK_ROWS;
            catalog.decode_block(id, catalog.row_end(row), &mut block, &mut inflate);
            let partial = catalog.row(row, &block);
            catalog.decode_block(id, usize::MAX, &mut block, &mut inflate);
            let full = catalog.row(row, &block);
            assert_eq!(partial, full);
            checked += 1;
        }
        assert!(checked > 20);
    }

    #[test]
    fn is_applicable_never_forces_catalog_load_when_uninitialized() {
        let cell: OnceLock<Option<Catalog>> = OnceLock::new();
        let registry = crate::engine::EngineRegistry::default();
        let unrelated = Query::parse("quarterly weather forecast", &registry, &[]);
        let matching = Query::parse("acme window functions", &registry, &[]);

        assert!(is_applicable_in(cell.get(), &unrelated));
        assert!(cell.get().is_none());

        let sample = index(|| SAMPLE.as_bytes()).unwrap();
        let _ = cell.set(Some(sample));
        assert!(is_applicable_in(cell.get(), &matching));
        assert!(!is_applicable_in(cell.get(), &unrelated));

        let failed: OnceLock<Option<Catalog>> = OnceLock::new();
        let _ = failed.set(None);
        assert!(!is_applicable_in(failed.get(), &matching));
    }

    #[test]
    #[ignore = "wall-clock benchmark; run explicitly"]
    fn bench_cold_catalog_load() {
        for run in 0..3 {
            let started = std::time::Instant::now();
            let catalog = load(CATALOG).expect("catalog");
            let elapsed = started.elapsed();
            let rows = catalog.row_flags.len();
            let bytes = catalog.blocks.len();
            println!(
                "cold load run {run}: {:.2} ms, rows={rows}, blocks={bytes}",
                elapsed.as_secs_f64() * 1000.0
            );
            drop(catalog);
        }
    }

    #[test]
    fn index_reads_input_in_a_single_pass() {
        let calls = std::cell::Cell::new(0);
        let catalog = index(|| {
            calls.set(calls.get() + 1);
            SAMPLE.as_bytes()
        })
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(
            catalog.search("acme create index")[0].url,
            "https://docs.acme.test/sql-createindex.html"
        );
    }

    #[test]
    fn query_tokenization_strips_hiragana_noise_after_concept_matching() {
        let mut out = Tokens::default();
        query_tokens_into("全文検索用の辞書を削除したい", &mut out);
        let extracted: Vec<&str> = out
            .iter()
            .map(|(_, word)| std::str::from_utf8(word).unwrap())
            .collect();
        assert_eq!(extracted, ["全文検索", "辞書", "削除"]);

        out.clear();
        query_tokens_into("自動的に消える条件を待って調べたい", &mut out);
        let extracted: Vec<&str> = out
            .iter()
            .map(|(_, word)| std::str::from_utf8(word).unwrap())
            .collect();
        assert_eq!(extracted, ["自動", "消える", "条件", "待って"]);
    }

    #[test]
    fn japanese_prose_queries_find_relevant_built_in_catalog_pages() {
        let pg_urls = catalog_urls("PostgreSQLで、全文検索用の辞書を削除したい");
        assert!(
            pg_urls
                .iter()
                .any(|url| url.contains("textsearch") || url.contains("dict")),
            "PostgreSQL query returned: {pg_urls:?}"
        );

        let docker_urls =
            catalog_urls("Dockerでビルド用の古いキャッシュが自動的に消える条件を調整したい");
        assert!(
            docker_urls
                .iter()
                .any(|url| url.contains("prune") || url.contains("cache")),
            "Docker query returned: {docker_urls:?}"
        );

        let rust_urls = catalog_urls(
            "Rustで作ったサーバーを止めるとき、処理中のスレッドを待ってから終わらせたい",
        );
        assert!(
            rust_urls.first().is_some_and(
                |url| url.ends_with("/book/ch21-03-graceful-shutdown-and-cleanup.html")
            ),
            "Rust query returned: {rust_urls:?}"
        );

        let js_urls =
            catalog_urls("JavaScriptのデスクトップ通知で、文字を右から左に表示する向きを調べたい");
        assert!(
            js_urls
                .iter()
                .any(|url| url.ends_with("/Web/API/Notification/dir")),
            "JavaScript query returned: {js_urls:?}"
        );
    }

    #[test]
    fn glossary_penalty_ranks_mdn_flexbox_guide_above_glossary() {
        const DATA: &str = "\
css,mdn\ten\thttps://developer.mozilla.org/en-US/docs/Glossary/Flexbox\tFlexbox - Glossary\t
css,mdn\ten\thttps://developer.mozilla.org/en-US/docs/Learn_web_development/Core/CSS_layout/Flexbox\tFlexbox - CSS layout - Learn web development\t
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        let guide_urls: Vec<String> = catalog
            .search("css flexbox mdn guide")
            .into_iter()
            .map(|row| row.url)
            .collect();
        assert_eq!(
            guide_urls,
            [
                "https://developer.mozilla.org/en-US/docs/Learn_web_development/Core/CSS_layout/Flexbox",
                "https://developer.mozilla.org/en-US/docs/Glossary/Flexbox",
            ]
        );

        for query in ["css flexbox glossary", "css flexbox とは"] {
            let urls: Vec<String> = catalog
                .search(query)
                .into_iter()
                .map(|row| row.url)
                .collect();
            assert_eq!(
                urls[0], "https://developer.mozilla.org/en-US/docs/Glossary/Flexbox",
                "{query}"
            );
        }
    }

    #[test]
    fn url_path_tokens_into_extracts_path_and_camelcase_segments() {
        let extract = |url: &str| -> Vec<String> {
            let mut out = Tokens::default();
            url_path_tokens_into(url, &mut out);
            out.iter()
                .map(|(_, word)| std::str::from_utf8(word).unwrap().to_owned())
                .collect()
        };

        let rust_fs = extract("https://doc.rust-lang.org/std/fs/struct.FileTimes.html");
        for expected in ["fs", "filetime", "file", "time"] {
            assert!(
                rust_fs.iter().any(|t| t == expected),
                "missing {expected} in {rust_fs:?}"
            );
        }
        for excluded in ["struct", "std", "html"] {
            assert!(
                !rust_fs.iter().any(|t| t == excluded),
                "unexpected {excluded} in {rust_fs:?}"
            );
        }

        let rust_book =
            extract("https://doc.rust-lang.org/book/ch21-03-graceful-shutdown-and-cleanup.html");
        for expected in ["graceful", "shutdown", "cleanup"] {
            assert!(
                rust_book.iter().any(|t| t == expected),
                "missing {expected} in {rust_book:?}"
            );
        }
        for excluded in ["ch21", "03", "book"] {
            assert!(
                !rust_book.iter().any(|t| t == excluded),
                "unexpected {excluded} in {rust_book:?}"
            );
        }

        let mdn = extract("https://developer.mozilla.org/en-US/docs/Web/API/MIDIOutput/clear");
        for expected in ["midioutput", "midi", "output", "clear"] {
            assert!(
                mdn.iter().any(|t| t == expected),
                "missing {expected} in {mdn:?}"
            );
        }
        for excluded in ["en", "us", "docs", "web", "api"] {
            assert!(
                !mdn.iter().any(|t| t == excluded),
                "unexpected {excluded} in {mdn:?}"
            );
        }
    }

    #[test]
    fn japanese_prose_query_finds_filetimes_via_url_path_tokens() {
        const DATA: &str = "\
rust\ten\thttps://doc.rust-lang.org/std/fs/struct.FileTimes.html\tFileTimes\t
rust\ten\thttps://doc.rust-lang.org/std/fs/struct.File.html\tFile\t
rust\ten\thttps://doc.rust-lang.org/std/time/struct.Instant.html\tInstant\t
rust\ten\thttps://doc.rust-lang.org/std/fs/fn.metadata.html\tmetadata\t
rust\ten\thttps://doc.rust-lang.org/std/path/struct.Path.html\tPath\t
rust\ten\thttps://doc.rust-lang.org/std/fs/struct.OpenOptions.html\tOpenOptions\t
";
        let catalog = index(|| DATA.as_bytes()).unwrap();
        let urls: Vec<String> = catalog
            .search("Rustでファイルの更新日時やアクセス日時を設定したい")
            .into_iter()
            .map(|row| row.url)
            .collect();
        assert_eq!(
            urls,
            ["https://doc.rust-lang.org/std/fs/struct.FileTimes.html"]
        );
    }

    #[test]
    fn prose_cjk_queries_return_up_to_eight_results() {
        let mut data = String::new();
        for i in 1..=10 {
            data.push_str(&format!(
                "acme\ten\thttps://acme.test/p{i:02}\tFile Time Page {i:02}\t\n"
            ));
        }
        let catalog = index(|| data.as_bytes()).unwrap();
        assert_eq!(catalog.search("acme file time").len(), MAX_RESULTS);
        assert_eq!(
            catalog
                .search("acmeでファイルの更新日時やアクセス日時を設定したい")
                .len(),
            8
        );
    }

    #[test]
    fn lookup_by_url_finds_a_real_page_and_rejects_unknown_urls() {
        let (title, project) =
            lookup_by_url("https://doc.rust-lang.org/book/ch10-00-generics.html")
                .expect("cataloged url");
        assert_eq!(
            title,
            "10. Generic Types, Traits, and Lifetimes - ch10 00 generics"
        );
        assert_eq!(project, "rust-lang");
        assert!(lookup_by_url("https://example.invalid/unknown.html").is_none());
    }

    #[test]
    fn matching_project_hosts_follow_named_projects_only() {
        assert_eq!(
            matching_project_hosts("Rustで非同期処理"),
            ["doc.rust-lang.org"]
        );
        let postgres = matching_project_hosts("PostgreSQLで関数");
        assert!(postgres.contains(&"www.postgresql.org".to_string()));
        assert!(postgres.contains(&"www.postgresql.jp".to_string()));
        assert!(matching_project_hosts("厚生労働省 感染症").is_empty());
    }

    #[test]
    fn howto_and_intrinsics_bias_and_camel_subtokens_behave_cleanly() {
        assert!(
            page_kind_bias(
                "https://docs.pytest.org/en/stable/how-to/fixtures.html",
                "pytest fixtures how to",
                false,
                false,
                false,
            ) > 0.0
        );
        assert_eq!(
            page_kind_bias(
                "https://docs.python.org/ja/3/howto/argparse.html",
                "python 入門 公式",
                true,
                false,
                false,
            ),
            0.0
        );
        assert!(
            page_kind_bias(
                "https://doc.rust-lang.org/std/intrinsics/fn.copy.html",
                "rust copy slice",
                false,
                false,
                false,
            ) < 0.0
        );
        assert_eq!(
            page_kind_bias(
                "https://doc.rust-lang.org/std/intrinsics/fn.copy.html",
                "rust intrinsics copy",
                false,
                false,
                false,
            ),
            0.0
        );
        let mut out = Tokens::default();
        camel_subtokens_into("NonZeroI8 SVGRectElement", &mut out);
        let tokens: Vec<String> = out
            .iter()
            .map(|(_, word)| std::str::from_utf8(word).unwrap().to_owned())
            .collect();
        for expected in ["non", "zero", "svg", "rect", "element"] {
            assert!(
                tokens.iter().any(|t| t == expected),
                "missing {expected} in {tokens:?}"
            );
        }
    }
}
