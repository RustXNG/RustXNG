//! Web UI strings, keyed by the interface locale preference.
//!
//! The preferences page has always offered an interface locale (the full
//! SearXNG locale table, `crate::locales`), but the templates were hardcoded
//! English, so picking a locale only changed search behaviour and number
//! formatting. This module is the smallest step that makes the preference
//! mean what it says: one struct of UI strings per translated language,
//! English as the fallback for every locale without a translation yet.
//! Adding a language is one more `UiStrings` constant plus one match arm in
//! [`for_locale`]; no template changes.
//!
//! Only text the server itself renders lives here. Engine names, category
//! keys, plugin ids, result content and API/JSON field names stay as they
//! are: they are identifiers or upstream content, not UI copy. Category
//! tabs and plugin descriptions are display labels for known ids, so they
//! are translated through [`UiStrings::category_label`] and
//! [`UiStrings::plugin_description`], falling back to the raw value for
//! anything user-supplied or unknown.

/// Every string the HTML templates and their option lists render.
#[derive(Debug, Clone, Copy)]
pub struct UiStrings {
    /// BCP 47 tag for `<html lang>`.
    pub lang: &'static str,
    // Navigation, shared by every page.
    pub primary_nav: &'static str,
    pub search: &'static str,
    pub preferences: &'static str,
    pub about: &'static str,
    pub stats: &'static str,
    // Home page.
    pub engines: &'static str,
    pub engines_title: &'static str,
    pub results_title: &'static str,
    pub suspended_title: &'static str,
    pub hint_shortcut: &'static str,
    pub hint_redirect: &'static str,
    pub hint_language: &'static str,
    pub based_on: &'static str,
    // Search form.
    pub search_placeholder: &'static str,
    pub time_range: &'static str,
    pub search_categories: &'static str,
    pub any_time: &'static str,
    pub past_day: &'static str,
    pub past_week: &'static str,
    pub past_month: &'static str,
    pub past_year: &'static str,
    // Results page.
    pub did_you_mean: &'static str,
    pub related: &'static str,
    pub results: &'static str,
    pub from: &'static str,
    pub search_profile_active: &'static str,
    pub no_results: &'static str,
    pub pagination: &'static str,
    pub previous: &'static str,
    pub page: &'static str,
    pub next: &'static str,
    pub unresponsive_engines: &'static str,
    pub suspended_engines: &'static str,
    pub seconds_remaining: &'static str,
    pub suspended: &'static str,
    pub timings: &'static str,
    pub engine: &'static str,
    pub time: &'static str,
    pub engine_data: &'static str,
    pub merged_results: &'static str,
    // Preferences page.
    pub language: &'static str,
    pub interface_locale: &'static str,
    pub safe_search: &'static str,
    pub autocomplete: &'static str,
    pub search_method: &'static str,
    pub theme: &'static str,
    pub max_pages: &'static str,
    pub proxy_image_results: &'static str,
    pub search_profile: &'static str,
    pub search_profile_intro: &'static str,
    pub normal: &'static str,
    pub prefer: &'static str,
    pub show_lower: &'static str,
    pub prefer_license: &'static str,
    pub license_note: &'static str,
    pub learn_topics: &'static str,
    pub automatic_ranking_note: &'static str,
    pub clear_learned_weights: &'static str,
    pub save_preferences: &'static str,
    pub categories: &'static str,
    pub disabled_engines: &'static str,
    pub plugins: &'static str,
    pub save: &'static str,
    pub reset_to_defaults: &'static str,
    pub off: &'static str,
    pub moderate: &'static str,
    pub strict: &'static str,
    pub no_preference: &'static str,
    /// Labels for the six search-profile topics, in `TOPICS` order.
    pub topics: [&'static str; 6],
    // About page. The intro sentence is split around its two links.
    pub about_intro_before: &'static str,
    pub about_intro_middle: &'static str,
    pub about_intro_after: &'static str,
    pub corresponding_source: &'static str,
    pub agpl_section: &'static str,
    pub base_url: &'static str,
    pub shortcut: &'static str,
    pub search_syntax: &'static str,
    pub syntax_one_engine: &'static str,
    pub syntax_whole_category: &'static str,
    pub syntax_redirect: &'static str,
    pub syntax_bang: &'static str,
    pub syntax_language: &'static str,
    pub syntax_time_limit: &'static str,
    pub about_footer: &'static str,
    // Stats page.
    pub statistics: &'static str,
    pub uptime: &'static str,
    pub searches: &'static str,
    pub engine_requests: &'static str,
    pub engine_errors: &'static str,
    pub engine_timeouts: &'static str,
    pub results_served: &'static str,
    pub cache_hits: &'static str,
    pub cache_entries: &'static str,
    pub bytes: &'static str,
    pub hits: &'static str,
    pub misses: &'static str,
    pub requests: &'static str,
    pub errors: &'static str,
    pub average: &'static str,
    pub resting: &'static str,
    pub circuit: &'static str,
    pub failure_rate: &'static str,
    pub samples: &'static str,
    pub open_for: &'static str,
    pub yes: &'static str,
    pub no: &'static str,
    pub empty_results: &'static str,
    pub no_engine_used: &'static str,
    pub metrics_in_memory: &'static str,
    // Error page.
    pub back_to_search: &'static str,
}

impl UiStrings {
    /// Display label for a known category tab; `None` keeps the raw name,
    /// so user-supplied categories render exactly as configured.
    pub fn category_label(&self, name: &str) -> Option<&'static str> {
        if self.lang == EN.lang {
            return None;
        }
        Some(match name {
            "general" => "Umum",
            "images" => "Gambar",
            "videos" => "Video",
            "news" => "Berita",
            "map" => "Peta",
            "music" => "Musik",
            "it" => "IT",
            "science" => "Sains",
            "files" => "Berkas",
            "social media" => "Media sosial",
            "repositories" => "Repositori",
            "packages" => "Paket",
            "code" => "Kode",
            _ => return None,
        })
    }

    /// Translated description for a built-in plugin id; `None` keeps the
    /// plugin's own description.
    pub fn plugin_description(&self, id: &str) -> Option<&'static str> {
        if self.lang == EN.lang {
            return None;
        }
        Some(match id {
            "hostnames" => "Tampilkan hostname dan gabungkan hasil dari situs yang sama.",
            "tracker_url_remover" => "Hapus pelacak dari URL hasil.",
            "self_info" => "Tampilkan alamat IP dan user agent Anda.",
            "time_zone" => "Tampilkan waktu saat ini di berbagai zona waktu.",
            "calculator" => "Uraikan dan selesaikan ekspresi matematika.",
            "hash_plugin" => "Kenali jenis hash.",
            "oa_doi_rewrite" => "Coba temukan versi open access dari tautan DOI.",
            "unit_converter" => "Konversi antar satuan.",
            _ => return None,
        })
    }
}

/// English, the fallback for every locale without a translation yet.
/// These are the exact strings the templates rendered before this module.
pub static EN: UiStrings = UiStrings {
    lang: "en",
    primary_nav: "Primary",
    search: "Search",
    preferences: "Preferences",
    about: "About",
    stats: "Stats",
    engines: "engines",
    engines_title: "Engines",
    results_title: "Results",
    suspended_title: "Suspended",
    hint_shortcut: "shortcut",
    hint_redirect: "redirect",
    hint_language: "language",
    based_on: "based on",
    search_placeholder: "Search the web...",
    time_range: "Time range",
    search_categories: "Search categories",
    any_time: "Any time",
    past_day: "Past day",
    past_week: "Past week",
    past_month: "Past month",
    past_year: "Past year",
    did_you_mean: "Did you mean",
    related: "Related:",
    results: "results",
    from: "from",
    search_profile_active: "Search profile active",
    no_results: "No results were returned for this query.",
    pagination: "Pagination",
    previous: "Previous",
    page: "Page",
    next: "Next",
    unresponsive_engines: "Engines that did not answer:",
    suspended_engines: "Engines paused after a block or rate limit:",
    seconds_remaining: "s remaining",
    suspended: "suspended",
    timings: "Timings",
    engine: "Engine",
    time: "Time",
    engine_data: "Engine data",
    merged_results: "merged results",
    language: "Language",
    interface_locale: "Interface locale",
    safe_search: "Safe search",
    autocomplete: "Autocomplete",
    search_method: "Search method",
    theme: "Theme",
    max_pages: "Maximum pages (0 = unlimited)",
    proxy_image_results: "Proxy image results",
    search_profile: "Search profile",
    search_profile_intro: "Adjust the order of closely ranked web results. All sources stay eligible.",
    normal: "Normal",
    prefer: "Prefer",
    show_lower: "Show lower",
    prefer_license: "Prefer a reported license",
    license_note: "Only matching item labels get a boost. Unknown licenses stay neutral.",
    learn_topics: "Learn from recent result topics",
    automatic_ranking_note: "Automatic ranking adjusts topics set to Normal. A 30-day cookie stores six topic weights, without queries, URLs or clicks.",
    clear_learned_weights: "Clear learned weights on save",
    save_preferences: "Save preferences",
    categories: "Categories",
    disabled_engines: "Disabled engines:",
    plugins: "Plugins",
    save: "Save",
    reset_to_defaults: "Reset to defaults",
    off: "Off",
    moderate: "Moderate",
    strict: "Strict",
    no_preference: "No preference",
    topics: [
        "Software & engineering",
        "Science & research",
        "News & current events",
        "Community & Q&A",
        "Reference & public resources",
        "Images, video & music",
    ],
    about_intro_before: "is a Rust rewrite of",
    about_intro_middle: ", distributed under the",
    about_intro_after: " licence.",
    corresponding_source: "Corresponding source:",
    agpl_section: "AGPL section 13",
    base_url: "Base URL:",
    shortcut: "Shortcut",
    search_syntax: "Search syntax",
    syntax_one_engine: "search one engine",
    syntax_whole_category: "search a whole category",
    syntax_redirect: "redirect to the first result",
    syntax_bang: "hand the query over to another service",
    syntax_language: "force a language",
    syntax_time_limit: "limit the search to 3 seconds",
    about_footer: "rustxng is based on SearXNG and keeps its AGPL-3.0-or-later licence.",
    statistics: "Statistics",
    uptime: "Uptime",
    searches: "Searches",
    engine_requests: "Engine requests",
    engine_errors: "Engine errors",
    engine_timeouts: "Engine timeouts",
    results_served: "Results served",
    cache_hits: "Cache hits",
    cache_entries: "Cache entries",
    bytes: "bytes",
    hits: "hits",
    misses: "misses",
    requests: "Requests",
    errors: "Errors",
    average: "Average",
    resting: "Resting",
    circuit: "Circuit",
    failure_rate: "Failure rate",
    samples: "Samples",
    open_for: "Open for",
    yes: "yes",
    no: "no",
    empty_results: "empty results",
    no_engine_used: "No engine has been used yet.",
    metrics_in_memory: "metrics are only kept in memory.",
    back_to_search: "Back to the search page",
};

/// Indonesian (Bahasa Indonesia). Terms Indonesian users already meet in
/// English every day (plugin, hostname, open access, cache, circuit) stay
/// in English where translating them would make the label harder to read.
pub static ID: UiStrings = UiStrings {
    lang: "id",
    primary_nav: "Utama",
    search: "Cari",
    preferences: "Preferensi",
    about: "Tentang",
    stats: "Statistik",
    engines: "mesin pencari",
    engines_title: "Mesin pencari",
    results_title: "Hasil",
    suspended_title: "Dijeda",
    hint_shortcut: "pintasan",
    hint_redirect: "pengalihan",
    hint_language: "bahasa",
    based_on: "berdasarkan",
    search_placeholder: "Cari di web...",
    time_range: "Rentang waktu",
    search_categories: "Kategori pencarian",
    any_time: "Kapan saja",
    past_day: "Sehari terakhir",
    past_week: "Seminggu terakhir",
    past_month: "Sebulan terakhir",
    past_year: "Setahun terakhir",
    did_you_mean: "Maksud Anda",
    related: "Terkait:",
    results: "hasil",
    from: "dari",
    search_profile_active: "Profil pencarian aktif",
    no_results: "Tidak ada hasil untuk pencarian ini.",
    pagination: "Halaman",
    previous: "Sebelumnya",
    page: "Halaman",
    next: "Berikutnya",
    unresponsive_engines: "Mesin pencari yang tidak menjawab:",
    suspended_engines: "Mesin pencari yang dijeda setelah diblokir atau kena batas laju:",
    seconds_remaining: "detik lagi",
    suspended: "dijeda",
    timings: "Waktu respons",
    engine: "Mesin pencari",
    time: "Waktu",
    engine_data: "Data mesin pencari",
    merged_results: "hasil gabungan",
    language: "Bahasa",
    interface_locale: "Bahasa antarmuka",
    safe_search: "Pencarian aman",
    autocomplete: "Lengkapan otomatis",
    search_method: "Metode pencarian",
    theme: "Tema",
    max_pages: "Halaman maksimum (0 = tanpa batas)",
    proxy_image_results: "Proksi hasil gambar",
    search_profile: "Profil pencarian",
    search_profile_intro: "Atur urutan hasil web yang peringkatnya berdekatan. Semua sumber tetap bisa muncul.",
    normal: "Normal",
    prefer: "Utamakan",
    show_lower: "Tampilkan lebih bawah",
    prefer_license: "Utamakan lisensi yang dilaporkan",
    license_note: "Hanya label item yang cocok yang naik peringkat. Lisensi yang tidak dikenal tetap netral.",
    learn_topics: "Belajar dari topik hasil terakhir",
    automatic_ranking_note: "Peringkat otomatis menyesuaikan topik yang diatur ke Normal. Cookie 30 hari menyimpan enam bobot topik, tanpa kueri, URL, atau klik.",
    clear_learned_weights: "Hapus bobot hasil belajar saat menyimpan",
    save_preferences: "Simpan preferensi",
    categories: "Kategori",
    disabled_engines: "Mesin pencari nonaktif:",
    plugins: "Plugin",
    save: "Simpan",
    reset_to_defaults: "Atur ulang ke bawaan",
    off: "Mati",
    moderate: "Sedang",
    strict: "Ketat",
    no_preference: "Tanpa preferensi",
    topics: [
        "Perangkat lunak & teknik",
        "Sains & riset",
        "Berita & peristiwa terkini",
        "Komunitas & tanya jawab",
        "Referensi & sumber publik",
        "Gambar, video & musik",
    ],
    about_intro_before: "adalah penulisan ulang",
    about_intro_middle: "dalam Rust, didistribusikan dengan lisensi",
    about_intro_after: ".",
    corresponding_source: "Kode sumber terkait:",
    agpl_section: "pasal 13 AGPL",
    base_url: "URL dasar:",
    shortcut: "Pintasan",
    search_syntax: "Sintaks pencarian",
    syntax_one_engine: "cari di satu mesin pencari",
    syntax_whole_category: "cari di satu kategori penuh",
    syntax_redirect: "alihkan ke hasil pertama",
    syntax_bang: "teruskan kueri ke layanan lain",
    syntax_language: "paksa satu bahasa",
    syntax_time_limit: "batasi pencarian sampai 3 detik",
    about_footer: "rustxng berdasarkan SearXNG dan tetap memakai lisensi AGPL-3.0-or-later.",
    statistics: "Statistik",
    uptime: "Waktu aktif",
    searches: "Pencarian",
    engine_requests: "Permintaan ke mesin pencari",
    engine_errors: "Galat mesin pencari",
    engine_timeouts: "Mesin pencari kehabisan waktu",
    results_served: "Hasil yang disajikan",
    cache_hits: "Cache kena",
    cache_entries: "Entri cache",
    bytes: "byte",
    hits: "kena",
    misses: "meleset",
    requests: "Permintaan",
    errors: "Galat",
    average: "Rata-rata",
    resting: "Istirahat",
    circuit: "Circuit",
    failure_rate: "Tingkat kegagalan",
    samples: "Sampel",
    open_for: "Terbuka selama",
    yes: "ya",
    no: "tidak",
    empty_results: "hasil kosong",
    no_engine_used: "Belum ada mesin pencari yang dipakai.",
    metrics_in_memory: "metrik hanya disimpan di memori.",
    back_to_search: "Kembali ke halaman pencarian",
};

/// UI strings for an interface locale (`id`, `id-ID`, `en-US`, ...).
/// Locales without a translation yet fall back to English, which is what
/// every locale rendered before this module existed.
pub fn for_locale(locale: &str) -> &'static UiStrings {
    let language = locale
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match language.as_str() {
        "id" => &ID,
        _ => &EN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indonesian_locales_get_indonesian_strings() {
        for locale in ["id", "id-ID", "id_ID", "ID"] {
            assert_eq!(for_locale(locale).lang, "id", "{locale}");
            assert_eq!(for_locale(locale).preferences, "Preferensi", "{locale}");
        }
    }

    #[test]
    fn untranslated_locales_fall_back_to_english() {
        for locale in ["", "en", "en-US", "ja", "ja-JP", "de-DE"] {
            assert_eq!(for_locale(locale).lang, "en", "{locale}");
            assert_eq!(for_locale(locale).preferences, "Preferences", "{locale}");
        }
    }

    #[test]
    fn category_and_plugin_labels_translate_only_when_known() {
        assert_eq!(ID.category_label("images"), Some("Gambar"));
        assert_eq!(ID.category_label("social media"), Some("Media sosial"));
        assert_eq!(ID.category_label("my own tab"), None);
        assert_eq!(EN.category_label("images"), None);
        assert_eq!(
            ID.plugin_description("calculator"),
            Some("Uraikan dan selesaikan ekspresi matematika.")
        );
        assert_eq!(ID.plugin_description("unknown_plugin"), None);
        assert_eq!(EN.plugin_description("calculator"), None);
    }
}
