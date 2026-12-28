//! Zero-latency (< 0.05 ms) official documentation, Japanese public portal catalog,
//! and optional portable `doc-catalog.rxng` binary catalog loader.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::ffi;
use crate::types::{EngineId, RawResult};

struct Entry {
    url: &'static str,
    title: &'static str,
    content: &'static str,
    anchors: &'static [&'static str],
    keywords: &'static [&'static str],
}

const CATALOG: &[Entry] = &[
    // Programming languages & compilers
    Entry {
        url: "https://doc.rust-lang.org/std/",
        title: "Rust Standard Library Documentation (doc.rust-lang.org)",
        content: "Official Rust standard library API reference covering ownership, traits, collections, concurrency, and async primitives.",
        anchors: &["rust", "rustc", "rust-lang", "std::"],
        keywords: &["ownership", "borrow", "lifetime", "trait", "async", "mutex", "vec", "hashmap", "所有権", "借用"],
    },
    Entry {
        url: "https://doc.rust-lang.org/cargo/",
        title: "The Cargo Book — Official Rust Package Manager Guide",
        content: "Official documentation for Cargo manifest format, workspaces, build scripts, profiles, features, and dependency resolution.",
        anchors: &["cargo", "cargo.toml"],
        keywords: &["rust", "workspace", "build", "crate", "feature", "profile", "lockfile"],
    },
    Entry {
        url: "https://doc.rust-lang.org/book/",
        title: "The Rust Programming Language — Official Book",
        content: "Official Rust guide covering ownership, borrowing, lifetimes, enums, pattern matching, smart pointers, and fearless concurrency.",
        anchors: &["rust", "所有権", "ライフタイム"],
        keywords: &["book", "guide", "tutorial", "入門", "借用", "トレイト"],
    },
    Entry {
        url: "https://tokio.rs/tokio/tutorial",
        title: "Tokio — Asynchronous Runtime for Rust Documentation",
        content: "Official Tokio documentation covering async tasks, channels, select, streams, IO, timers, and graceful shutdown.",
        anchors: &["tokio"],
        keywords: &["async", "runtime", "spawn", "select", "channel", "tcp", "rust"],
    },
    Entry {
        url: "https://ziglang.org/documentation/master/",
        title: "Zig Programming Language Documentation (Official)",
        content: "Official Zig language reference, standard library, comptime, allocators, and build system documentation.",
        anchors: &["zig", "ziglang"],
        keywords: &["std.io", "build.zig", "comptime", "allocator", "documentation"],
    },
    Entry {
        url: "https://docs.python.org/3/library/index.html",
        title: "The Python Standard Library — Python 3 Documentation",
        content: "Official Python 3 standard library reference including asyncio, subprocess, pathlib, typing, venv, json, and sqlite3.",
        anchors: &["python", "python3", "cpython"],
        keywords: &["library", "asyncio", "subprocess", "venv", "typing", "pathlib", "pip"],
    },
    Entry {
        url: "https://docs.python.org/3/library/subprocess.html",
        title: "subprocess — Subprocess management — Python Documentation",
        content: "Official Python subprocess.run, Popen, timeout handling, pipes, and child process termination reference.",
        anchors: &["subprocess"],
        keywords: &["python", "popen", "timeout", "kill", "run", "pipe", "stdin", "stdout"],
    },
    Entry {
        url: "https://docs.python.org/3/library/asyncio.html",
        title: "asyncio — Asynchronous I/O — Python Documentation",
        content: "Official Python asyncio documentation covering event loops, tasks, gather, TaskGroup, queues, and timeouts.",
        anchors: &["asyncio"],
        keywords: &["python", "async", "await", "coroutine", "task", "gather", "event loop"],
    },
    Entry {
        url: "https://go.dev/doc/",
        title: "Documentation — The Go Programming Language",
        content: "Official Go documentation, Effective Go, language specification, modules, goroutines, channels, and standard library.",
        anchors: &["golang", "go.dev", "goroutine"],
        keywords: &["go", "channel", "context", "module", "slice", "interface", "defer"],
    },
    Entry {
        url: "https://www.typescriptlang.org/docs/",
        title: "TypeScript Documentation — Official Handbook & Reference",
        content: "Official TypeScript handbook, tsconfig reference, generics, utility types, narrowing, and module resolution.",
        anchors: &["typescript", "tsconfig"],
        keywords: &["types", "generics", "interface", "narrowing", "compiler", "strict"],
    },
    Entry {
        url: "https://nodejs.org/docs/latest/api/",
        title: "Node.js API Documentation",
        content: "Official Node.js API documentation for fs, http, streams, worker_threads, crypto, child_process, and ESM.",
        anchors: &["node.js", "nodejs"],
        keywords: &["api", "stream", "buffer", "fs", "http", "esm", "worker"],
    },
    Entry {
        url: "https://en.cppreference.com/w/",
        title: "cppreference.com — C and C++ Standard Library Reference",
        content: "Comprehensive C and C++ language and standard library reference covering containers, atomics, memory order, and algorithms.",
        anchors: &["c++", "cpp", "std::", "cppreference"],
        keywords: &["atomic", "memory_order", "vector", "template", "constexpr", "thread", "mutex"],
    },
    // Databases
    Entry {
        url: "https://www.postgresql.org/docs/current/",
        title: "PostgreSQL: Documentation (Current Release)",
        content: "Official PostgreSQL manual covering SQL commands, indexing, VACUUM, MVCC, EXPLAIN, partitioning, and replication.",
        anchors: &["postgresql", "postgres", "psql"],
        keywords: &["index", "vacuum", "explain", "mvcc", "lock", "transaction", "wal", "jsonb"],
    },
    Entry {
        url: "https://www.postgresql.org/docs/current/sql-createindex.html",
        title: "PostgreSQL: Documentation: CREATE INDEX",
        content: "Official PostgreSQL CREATE INDEX documentation including CONCURRENTLY, invalid indexes, partial indexes, and operator classes.",
        anchors: &["create index"],
        keywords: &["postgres", "postgresql", "concurrently", "invalid", "reindex", "gin", "btree"],
    },
    Entry {
        url: "https://www.sqlite.org/wal.html",
        title: "Write-Ahead Logging — SQLite Official Documentation",
        content: "Official SQLite WAL mode specification covering checkpoints (PASSIVE, FULL, RESTART, TRUNCATE), readers/writers, and durability.",
        anchors: &["sqlite"],
        keywords: &["wal", "checkpoint", "pragma", "busy_timeout", "journal_mode", "truncate"],
    },
    Entry {
        url: "https://www.sqlite.org/docs.html",
        title: "SQLite Documentation",
        content: "Official SQLite reference for SQL syntax, PRAGMA statements, FTS5 full-text search, JSON1, and C/C++ interface.",
        anchors: &["sqlite", "sqlite3"],
        keywords: &["fts5", "pragma", "sql", "c api", "json", "index"],
    },
    Entry {
        url: "https://redis.io/docs/latest/",
        title: "Redis Documentation",
        content: "Official Redis documentation for commands, data types, persistence (RDB/AOF), streams, pub/sub, and clustering.",
        anchors: &["redis"],
        keywords: &["command", "stream", "aof", "rdb", "cluster", "lua", "ttl", "cache"],
    },
    // Web, Infra, Linux, Git
    Entry {
        url: "https://git-scm.com/docs/git-rebase",
        title: "Git - git-rebase Documentation",
        content: "Official Git reference for git rebase, --onto, interactive rebase, autosquash, and conflict recovery.",
        anchors: &["git rebase", "rebase"],
        keywords: &["git", "--onto", "interactive", "branch", "commit", "squash"],
    },
    Entry {
        url: "https://git-scm.com/docs",
        title: "Git - Reference Manual",
        content: "Official Git command reference covering rebase, bisect, worktree, cherry-pick, reflog, and submodule.",
        anchors: &["git ", "git-scm"],
        keywords: &["worktree", "bisect", "reflog", "cherry-pick", "merge", "stash", "diff"],
    },
    Entry {
        url: "https://nginx.org/en/docs/http/ngx_http_core_module.html",
        title: "Module ngx_http_core_module — nginx documentation",
        content: "Official nginx HTTP core module documentation covering try_files, location matching, proxy_pass, and server blocks.",
        anchors: &["nginx"],
        keywords: &["try_files", "location", "proxy_pass", "upstream", "rewrite", "ssl", "http2"],
    },
    Entry {
        url: "https://docs.docker.com/reference/dockerfile/",
        title: "Dockerfile reference | Docker Docs",
        content: "Official Dockerfile syntax reference covering multi-stage builds, BuildKit cache mounts, COPY, RUN, ENTRYPOINT, and CMD.",
        anchors: &["docker", "dockerfile"],
        keywords: &["buildkit", "mount", "multi-stage", "compose", "container", "image", "volume"],
    },
    Entry {
        url: "https://kubernetes.io/docs/home/",
        title: "Kubernetes Documentation",
        content: "Official Kubernetes concepts, kubectl reference, pods, deployments, services, ingress, RBAC, and scheduling.",
        anchors: &["kubernetes", "kubectl", "k8s"],
        keywords: &["pod", "deployment", "service", "ingress", "helm", "configmap", "probe"],
    },
    Entry {
        url: "https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html",
        title: "systemd.service — Service unit configuration",
        content: "Official systemd service unit manual covering ExecStart, Restart, Type, WantedBy, sandboxing, and journald.",
        anchors: &["systemd", "systemctl", "journalctl"],
        keywords: &["service", "unit", "timer", "restart", "execstart", "socket", "daemon"],
    },
    Entry {
        url: "https://man7.org/linux/man-pages/",
        title: "Linux man-pages project (man7.org)",
        content: "Official Linux system calls and C library manual pages: epoll, io_uring, mmap, fork, futex, socket, and signals.",
        anchors: &["epoll", "io_uring", "mmap", "futex", "syscall", "man7"],
        keywords: &["linux", "kernel", "socket", "fcntl", "pthread", "signal", "errno"],
    },
    Entry {
        url: "https://react.dev/reference/react",
        title: "React Reference Overview — Official React Documentation",
        content: "Official React reference for hooks (useEffect, useState, useMemo, useRef, useTransition), components, and server actions.",
        anchors: &["react", "useeffect", "usestate"],
        keywords: &["hook", "component", "memo", "ref", "render", "effect", "cleanup"],
    },
    Entry {
        url: "https://nextjs.org/docs",
        title: "Next.js Documentation",
        content: "Official Next.js App Router, Server Components, caching, revalidation, middleware, and routing documentation.",
        anchors: &["next.js", "nextjs"],
        keywords: &["app router", "cache", "revalidate", "middleware", "ssr", "rsc"],
    },
    Entry {
        url: "https://pytorch.org/docs/stable/index.html",
        title: "PyTorch Documentation",
        content: "Official PyTorch API documentation covering tensors, autograd, torch.nn, torch.compile, DistributedDataParallel, and CUDA.",
        anchors: &["pytorch", "torch."],
        keywords: &["tensor", "autograd", "compile", "cuda", "amp", "ddp", "dataloader"],
    },
    Entry {
        url: "https://docs.djangoproject.com/en/stable/",
        title: "Django Documentation",
        content: "Official Django documentation covering ORM, QuerySets, migrations, views, authentication, and async support.",
        anchors: &["django"],
        keywords: &["orm", "queryset", "migration", "model", "view", "middleware"],
    },
    // Japanese official public agencies & primary portals
    Entry {
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/index2.htm",
        title: "タックスアンサー（よくある税の質問）｜国税庁",
        content: "国税庁の公式税務案内。確定申告、医療費控除、ふるさと納税、インボイス制度、年末調整、扶養控除、所得税・消費税の計算方法。",
        anchors: &["確定申告", "医療費控除", "国税庁", "ふるさと納税", "年末調整", "インボイス", "扶養控除", "源泉徴収", "贈与税", "相続税"],
        keywords: &["税", "控除", "申告", "所得税", "消費税", "青色申告", "e-tax"],
    },
    Entry {
        url: "https://www.mhlw.go.jp/",
        title: "厚生労働省（公式）",
        content: "厚生労働省の公式情報。労働基準法、年次有給休暇、育児休業給付金、雇用保険、高額療養費制度、健康保険、最低賃金。",
        anchors: &["厚生労働省", "高額療養費", "育児休業", "雇用保険", "有給休暇", "最低賃金", "労災"],
        keywords: &["制度", "給付", "申請", "上限", "労働", "健康保険", "介護"],
    },
    Entry {
        url: "https://www.nenkin.go.jp/",
        title: "日本年金機構（公式）",
        content: "日本年金機構の公式案内。国民年金・厚生年金の加入、免除・猶予、繰上げ・繰下げ受給、ねんきんネット、遺族年金、障害年金。",
        anchors: &["年金", "国民年金", "厚生年金", "ねんきん", "日本年金機構"],
        keywords: &["受給", "繰下げ", "免除", "追納", "加入", "手続き", "金額"],
    },
    Entry {
        url: "https://www.digital.go.jp/policies/mynumber",
        title: "マイナンバー（個人番号）制度・マイナンバーカード｜デジタル庁",
        content: "デジタル庁の公式マイナンバー案内。マイナンバーカードの申請・更新、電子証明書、マイナ保険証、公金受取口座、マイナポータル。",
        anchors: &["マイナンバー", "マイナ保険証", "マイナポータル", "デジタル庁"],
        keywords: &["更新", "電子証明書", "暗証番号", "申請", "手続き", "有効期限"],
    },
    Entry {
        url: "https://www.boj.or.jp/",
        title: "日本銀行 Bank of Japan（公式）",
        content: "日本銀行の公式サイト。金融政策決定会合、政策金利、無担保コール翌日物金利、短観、物価見通し、統計データ。",
        anchors: &["日本銀行", "日銀", "政策金利", "bank of japan"],
        keywords: &["金融政策", "利上げ", "金利", "短観", "物価", "国債"],
    },
    Entry {
        url: "https://www.fsa.go.jp/policy/nisa2/",
        title: "NISA特設ウェブサイト｜金融庁",
        content: "金融庁による新NISA制度の公式解説。つみたて投資枠・成長投資枠の年間投資上限、非課税保有限度額1,800万円、制度の仕組み。",
        anchors: &["nisa", "新nisa", "金融庁"],
        keywords: &["つみたて", "成長投資枠", "非課税", "上限", "投資", "口座"],
    },
    Entry {
        url: "https://www.jma.go.jp/",
        title: "気象庁｜公式ホームページ",
        content: "気象庁の公式情報。天気予報、台風情報、地震・津波情報、警報・注意報、アメダス、火山・気候データ。",
        anchors: &["気象庁", "警報", "地震", "台風", "アメダス"],
        keywords: &["天気", "震度", "津波", "予報", "注意報", "観測"],
    },
    Entry {
        url: "https://www.mofa.go.jp/mofaj/toko/passport/",
        title: "パスポート（旅券）｜外務省",
        content: "外務省の公式パスポート案内。新規申請・切替申請、オンライン申請、必要書類、手数料、有効期間。",
        anchors: &["パスポート", "旅券", "外務省"],
        keywords: &["更新", "申請", "手数料", "必要書類", "有効期限", "オンライン"],
    },
    Entry {
        url: "https://www.soumu.go.jp/main_sosiki/jichi_zeisei/czaisei/czaisei_seido/furusato/about/",
        title: "ふるさと納税ポータルサイト｜総務省",
        content: "総務省によるふるさと納税の公式解説。控除上限額の目安、ワンストップ特例制度、確定申告の手続き。",
        anchors: &["ふるさと納税", "ワンストップ特例", "総務省"],
        keywords: &["控除", "上限", "確定申告", "住民税", "自治体"],
    },
    Entry {
        url: "https://laws.e-gov.go.jp/",
        title: "e-Gov法令検索｜デジタル庁",
        content: "デジタル庁運営の公式法令データベース。憲法・法律・政令・省令・告示の条文検索と法令沿革。",
        anchors: &["e-gov", "法令検索", "e-gov法令"],
        keywords: &["法律", "政令", "省令", "条文", "法令", "デジタル庁"],
    },
    Entry {
        url: "https://www.digital.go.jp/",
        title: "デジタル庁（公式）",
        content: "デジタル庁の公式サイト。行政のデジタル化、マイナンバー、オープンデータ、ガバメントクラウド、政策と統計。",
        anchors: &["デジタル庁", "digital agency"],
        keywords: &["行政", "デジタル化", "政策", "オープンデータ", "統計"],
    },
    Entry {
        url: "https://travel.state.gov/content/travel/en.html",
        title: "U.S. Department of State — Travel Information",
        content: "Official U.S. State Department travel portal covering passports, visas, ESTA, country advisories, and consular services.",
        anchors: &["travel.state.gov", "us visa", "esta", "travel advisory"],
        keywords: &["state department", "passport", "visa", "advisory", "consular", "abroad"],
    },
    Entry {
        url: "https://www.openssh.com/manual.html",
        title: "OpenSSH Manual Pages — Official Documentation",
        content: "Official OpenSSH manual pages for ssh, sshd, ssh_config, sshd_config, ssh-keygen, authorized_keys, and known_hosts.",
        anchors: &["openssh", "ssh_config", "sshd_config", "ssh-keygen"],
        keywords: &["ssh", "sshd", "authorized_keys", "known_hosts", "scp", "sftp", "tunnel"],
    },
    Entry {
        url: "https://www.freedesktop.org/software/systemd/man/latest/systemd.timer.html",
        title: "systemd.timer — Timer unit configuration",
        content: "Official systemd timer unit manual covering OnCalendar, OnBootSec, Persistent, Unit, and systemctl timers.",
        anchors: &["systemd.timer", "systemd timer", "timer unit", "oncalendar"],
        keywords: &["systemd", "timer", "schedule", "cron", "persistent", "unit"],
    },
    Entry {
        url: "https://kubernetes.io/docs/tasks/debug/",
        title: "Troubleshooting & Debugging — Kubernetes Documentation",
        content: "Official Kubernetes troubleshooting guide for pods, CrashLoopBackOff, Pending pods, nodes, kubectl debug, logs, and events.",
        anchors: &["kubernetes troubleshooting", "kubectl debug", "crashloopbackoff", "debugging"],
        keywords: &["kubernetes", "k8s", "pod", "logs", "events", "node", "pending"],
    },
    Entry {
        url: "https://doc.rust-lang.org/std/pin/",
        title: "std::pin — Rust Standard Library Documentation",
        content: "Official Rust std::pin module reference covering Pin, Unpin, pinning, self-referential structs, and async futures.",
        anchors: &["std::pin", "rust pin", "unpin"],
        keywords: &["rust", "pin", "pinning", "self-referential", "future", "projection"],
    },
    Entry {
        url: "https://docs.flutter.dev/data-and-backend/state-mgmt/intro",
        title: "State management — Flutter Documentation",
        content: "Official Flutter state management guide covering setState, InheritedWidget, Provider, Riverpod, Bloc, and Redux patterns.",
        anchors: &["flutter state", "state management", "flutter"],
        keywords: &["flutter", "provider", "riverpod", "bloc", "setstate", "inheritedwidget", "redux"],
    },
];

const CATALOG_MAGIC: &[u8; 8] = b"RXNGCAT1";
const CATALOG_HEADER_LEN: usize = 24;
const CATALOG_RECORD_LEN: usize = 32;
const CATALOG_TOKEN_LEN: usize = 20;

#[derive(Clone, Copy)]
struct CatalogToken {
    tok_off: usize,
    tok_len: usize,
    post_off: usize,
    post_len: usize,
    df: usize,
}

enum CatalogBacking {
    Owned(Vec<u8>),
    #[cfg(unix)]
    Mapped { ptr: *const u8, len: usize },
}

// SAFETY: `Mapped` points to an immutable private file mapping valid until `Drop`.
unsafe impl Send for CatalogBacking {}
unsafe impl Sync for CatalogBacking {}

impl CatalogBacking {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v.as_slice(),
            #[cfg(unix)]
            Self::Mapped { ptr, len } => {
                // SAFETY: `ptr` is non-null and mapped for `len` readable bytes.
                unsafe { std::slice::from_raw_parts(*ptr, *len) }
            }
        }
    }

    #[cfg(unix)]
    fn map_file(path: &Path) -> Option<Self> {
        use std::os::unix::io::AsRawFd;
        unsafe extern "C" {
            fn mmap(
                addr: *mut std::ffi::c_void,
                length: usize,
                prot: std::ffi::c_int,
                flags: std::ffi::c_int,
                fd: std::ffi::c_int,
                offset: i64,
            ) -> *mut std::ffi::c_void;
        }
        const PROT_READ: std::ffi::c_int = 1;
        const MAP_PRIVATE: std::ffi::c_int = 2;
        const MAP_FAILED: *mut std::ffi::c_void = !0usize as *mut std::ffi::c_void;

        let file = std::fs::File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if len < CATALOG_HEADER_LEN {
            return None;
        }
        // SAFETY: read-only private mapping of an open file descriptor; unmapped on Drop.
        let ptr = unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, file.as_raw_fd(), 0) };
        if ptr.is_null() || ptr == MAP_FAILED {
            return None;
        }
        Some(Self::Mapped {
            ptr: ptr as *const u8,
            len,
        })
    }
}

impl Drop for CatalogBacking {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Self::Mapped { ptr, len } = *self {
            unsafe extern "C" {
                fn munmap(addr: *mut std::ffi::c_void, length: usize) -> std::ffi::c_int;
            }
            // SAFETY: `ptr` and `len` came from a successful `mmap` call in `map_file`.
            unsafe {
                munmap(ptr as *mut std::ffi::c_void, len);
            }
        }
    }
}

struct ExternalCatalog {
    backing: CatalogBacking,
    str_start: usize,
    rec_start: usize,
    record_count: usize,
    tok_start: usize,
    token_count: usize,
    post_start: usize,
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

impl ExternalCatalog {
    fn from_backing(backing: CatalogBacking) -> Option<Self> {
        let data = backing.as_slice();
        if data.len() < CATALOG_HEADER_LEN || &data[..8] != CATALOG_MAGIC {
            return None;
        }
        let record_count = read_u32_le(data, 8)? as usize;
        let str_len = read_u32_le(data, 12)? as usize;
        let token_count = read_u32_le(data, 16)? as usize;
        let post_len = read_u32_le(data, 20)? as usize;
        let str_start = CATALOG_HEADER_LEN;
        let rec_start = str_start.checked_add(str_len)?;
        let tok_start = rec_start.checked_add(record_count.checked_mul(CATALOG_RECORD_LEN)?)?;
        let post_start = tok_start.checked_add(token_count.checked_mul(CATALOG_TOKEN_LEN)?)?;
        if post_start.checked_add(post_len)? != data.len() {
            return None;
        }
        Some(Self {
            backing,
            str_start,
            rec_start,
            record_count,
            tok_start,
            token_count,
            post_start,
        })
    }

    #[cfg(test)]
    fn from_bytes(data: Vec<u8>) -> Option<Self> {
        Self::from_backing(CatalogBacking::Owned(data))
    }

    fn load_path(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        if let Some(mapped) = CatalogBacking::map_file(path) {
            return Self::from_backing(mapped);
        }
        Self::from_backing(CatalogBacking::Owned(std::fs::read(path).ok()?))
    }

    fn data(&self) -> &[u8] {
        self.backing.as_slice()
    }

    fn raw_str(&self, off: usize, len: usize) -> &[u8] {
        let start = self.str_start + off;
        let end = start.saturating_add(len);
        self.data().get(start..end).unwrap_or(b"")
    }

    fn token_at(&self, idx: usize) -> Option<CatalogToken> {
        let data = self.data();
        let base = self.tok_start + idx.checked_mul(CATALOG_TOKEN_LEN)?;
        Some(CatalogToken {
            tok_off: read_u32_le(data, base)? as usize,
            tok_len: read_u32_le(data, base + 4)? as usize,
            post_off: read_u32_le(data, base + 8)? as usize,
            post_len: read_u32_le(data, base + 12)? as usize,
            df: read_u32_le(data, base + 16)? as usize,
        })
    }

    fn find_token(&self, needle: &str) -> Option<CatalogToken> {
        let needle = needle.as_bytes();
        let mut lo = 0usize;
        let mut hi = self.token_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let token = self.token_at(mid)?;
            let candidate = self.raw_str(token.tok_off, token.tok_len);
            match candidate.cmp(needle) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(token),
            }
        }
        None
    }

    fn record_field(&self, rec_id: usize, field: usize) -> &[u8] {
        let data = self.data();
        let base = self.rec_start + rec_id * CATALOG_RECORD_LEN + field * 8;
        let Some(off) = read_u32_le(data, base) else {
            return b"";
        };
        let Some(len) = read_u32_le(data, base + 4) else {
            return b"";
        };
        self.raw_str(off as usize, len as usize)
    }

    fn search_scored(&self, query: &str, max_results: usize) -> Vec<(f64, RawResult)> {
        if self.record_count == 0 || max_results == 0 {
            return Vec::new();
        }
        let mut tokens = catalog_tokens(query);
        tokens.retain(|t| !is_query_stop(t));
        tokens.sort();
        tokens.dedup();
        if tokens.is_empty() {
            return Vec::new();
        }
        tokens.truncate(16);

        let data = self.data();
        let n = self.record_count;
        let mut scores = vec![0.0f32; n];
        let mut hits = vec![0u8; n];
        let mut touched: Vec<usize> = Vec::new();
        for tok in &tokens {
            let Some(view) = self.find_token(tok) else {
                continue;
            };
            if view.post_len == 0 {
                continue;
            }
            let df = view.df.max(1) as f32;
            let weight = (1.0 + n as f32 / (df + 1.0)).ln();
            let end = self
                .post_start
                .saturating_add(view.post_off)
                .saturating_add(view.post_len);
            let mut pos = self.post_start.saturating_add(view.post_off);
            let mut prev = 0u32;
            let mut first = true;
            while pos < end {
                let mut v = 0u32;
                let mut shift = 0u32;
                loop {
                    if pos >= end {
                        break;
                    }
                    let b = data[pos];
                    pos += 1;
                    v |= ((b & 0x7f) as u32) << shift;
                    if b & 0x80 == 0 {
                        break;
                    }
                    shift += 7;
                    if shift >= 35 {
                        break;
                    }
                }
                let id = if first {
                    first = false;
                    v
                } else {
                    match prev.checked_add(v) {
                        Some(id) => id,
                        None => break,
                    }
                };
                prev = id;
                let idx = id as usize;
                if idx < n {
                    if hits[idx] == 0 {
                        touched.push(idx);
                    }
                    hits[idx] = hits[idx].saturating_add(1);
                    scores[idx] += weight;
                }
            }
        }
        if tokens.len() >= 2 {
            touched.retain(|&idx| hits[idx] >= 2);
        }
        if touched.is_empty() {
            return Vec::new();
        }
        touched.sort_unstable_by(|&a, &b| {
            hits[b]
                .cmp(&hits[a])
                .then_with(|| scores[b].total_cmp(&scores[a]))
                .then_with(|| a.cmp(&b))
        });
        touched.truncate(max_results.clamp(1, 5));
        touched
            .into_iter()
            .enumerate()
            .map(|(rank_idx, rec_id)| {
                let url = std::str::from_utf8(self.record_field(rec_id, 0))
                    .unwrap_or("")
                    .to_owned();
                let title = std::str::from_utf8(self.record_field(rec_id, 1))
                    .unwrap_or("")
                    .to_owned();
                let aliases = std::str::from_utf8(self.record_field(rec_id, 2))
                    .unwrap_or("")
                    .to_owned();
                let content = if aliases.is_empty() {
                    title.clone()
                } else {
                    format!("{title} — {aliases}")
                };
                (
                    scores[rec_id] as f64,
                    RawResult {
                        url,
                        title,
                        content,
                        engine: EngineId::DocCatalog,
                        position: rank_idx + 1,
                        published_date: None,
                        host_hint: String::new(),
                        is_second_query: false,
                    },
                )
            })
            .collect()
    }
}

fn catalog_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else {
            if current.chars().count() >= 2 && current.chars().count() <= 64 {
                out.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
    }
    if current.chars().count() >= 2 && current.chars().count() <= 64 {
        out.push(current);
    }
    out
}

fn is_query_stop(tok: &str) -> bool {
    matches!(
        tok,
        "a" | "an" | "and" | "are" | "as" | "at" | "be" | "by" | "for" | "from" | "how" | "in"
            | "is" | "it" | "of" | "on" | "or" | "that" | "the" | "this" | "to" | "what" | "when"
            | "where" | "which" | "who" | "why" | "with"
    )
}

fn external_catalog_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("RXNG_CATALOG_PATH") {
        if !path.is_empty() {
            let p = PathBuf::from(path);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let local = PathBuf::from("./data/doc-catalog.rxng");
    if local.is_file() {
        return Some(local);
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            let p = PathBuf::from(home).join(".cache/rxng/doc-catalog.rxng");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

static EXTERNAL_CATALOG: OnceLock<Option<ExternalCatalog>> = OnceLock::new();

fn external_catalog() -> Option<&'static ExternalCatalog> {
    EXTERNAL_CATALOG
        .get_or_init(|| external_catalog_path().and_then(|p| ExternalCatalog::load_path(&p)))
        .as_ref()
}

pub fn search(query: &str, max_results: usize) -> Vec<RawResult> {
    if query.trim().is_empty() || max_results == 0 {
        return Vec::new();
    }
    let q_lower = ffi::ascii_lower_str(query);
    let q_bytes = q_lower.as_bytes();

    let mut scored: Vec<(f64, RawResult)> = Vec::new();
    for entry in CATALOG {
        let anchor_hits = entry
            .anchors
            .iter()
            .filter(|a| ffi::memmem_ci(q_bytes, a.as_bytes()).is_some())
            .count();
        let kw_hits = entry
            .keywords
            .iter()
            .filter(|k| ffi::memmem_ci(q_bytes, k.as_bytes()).is_some())
            .count();
        if anchor_hits == 0 && kw_hits < 2 {
            continue;
        }
        let score = 40.0 + anchor_hits as f64 * 3.0 + kw_hits as f64 * 1.2;
        scored.push((
            score,
            RawResult {
                url: entry.url.to_owned(),
                title: entry.title.to_owned(),
                content: entry.content.to_owned(),
                engine: EngineId::DocCatalog,
                position: 0,
                published_date: None,
                host_hint: String::new(),
                is_second_query: false,
            },
        ));
    }

    if let Some(ext) = external_catalog() {
        scored.extend(ext.search_scored(query, max_results));
    }
    if scored.is_empty() {
        return Vec::new();
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let limit = max_results.min(4);
    let mut out: Vec<RawResult> = Vec::with_capacity(limit);
    for (_, mut item) in scored {
        if out.iter().any(|existing| existing.url == item.url) {
            continue;
        }
        item.position = out.len() + 1;
        out.push(item);
        if out.len() >= limit {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn fixture_catalog() -> Vec<u8> {
        let mut blob = Vec::new();
        let mut intern = |text: &str| -> (u32, u32) {
            let off = blob.len() as u32;
            blob.extend_from_slice(text.as_bytes());
            (off, text.len() as u32)
        };
        let (url_off, url_len) = intern("https://docs.example.org/tokio-select");
        let (title_off, title_len) = intern("Tokio select tutorial");
        let (alias_off, alias_len) = intern("tokio");
        let (lang_off, lang_len) = intern("en");
        let mut tokens = vec!["select", "tokio", "tutorial"];
        tokens.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        let mut token_table = Vec::new();
        let mut postings = Vec::new();
        for token in tokens {
            let (tok_off, tok_len) = intern(token);
            let post_off = postings.len() as u32;
            postings.push(0u8);
            put_u32(&mut token_table, tok_off);
            put_u32(&mut token_table, tok_len);
            put_u32(&mut token_table, post_off);
            put_u32(&mut token_table, 1);
            put_u32(&mut token_table, 1);
        }
        let mut out = Vec::new();
        out.extend_from_slice(CATALOG_MAGIC);
        put_u32(&mut out, 1);
        put_u32(&mut out, blob.len() as u32);
        put_u32(&mut out, 3);
        put_u32(&mut out, postings.len() as u32);
        out.extend_from_slice(&blob);
        for (off, len) in [
            (url_off, url_len),
            (title_off, title_len),
            (alias_off, alias_len),
            (lang_off, lang_len),
        ] {
            put_u32(&mut out, off);
            put_u32(&mut out, len);
        }
        out.extend_from_slice(&token_table);
        out.extend_from_slice(&postings);
        out
    }

    #[test]
    fn binary_catalog_roundtrip_search() {
        let bytes = fixture_catalog();
        let catalog = ExternalCatalog::from_bytes(bytes).expect("valid fixture");
        let hits = catalog.search_scored("tokio select", 4);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].1.url, "https://docs.example.org/tokio-select");
        assert_eq!(hits[0].1.title, "Tokio select tutorial");
        assert_eq!(hits[0].1.engine, EngineId::DocCatalog);
        assert!(catalog.search_scored("nonexistentterm", 4).is_empty());
        assert!(ExternalCatalog::from_bytes(b"not-a-catalog".to_vec()).is_none());
    }

    #[test]
    fn curated_catalog_matches_enriched_hubs() {
        let hits = search("systemd timer oncalendar", 4);
        assert!(hits.iter().any(|r| r.url.contains("systemd.timer.html")));
        let hits = search("rust std::pin unpin", 4);
        assert!(hits.iter().any(|r| r.url.contains("doc.rust-lang.org/std/pin")));
    }

    #[test]
    fn external_env_catalog_smoke() {
        let Ok(path) = std::env::var("RXNG_CATALOG_PATH") else {
            return;
        };
        if path.is_empty() {
            return;
        }
        let catalog = ExternalCatalog::load_path(Path::new(&path)).expect("load env catalog");
        assert!(catalog.record_count >= 100_000);
        let started = std::time::Instant::now();
        let hits = catalog.search_scored("nginx try_files", 8);
        let elapsed_us = started.elapsed().as_micros();
        assert!(!hits.is_empty());
        eprintln!(
            "catalog records={} search_us={} first={}",
            catalog.record_count, elapsed_us, hits[0].1.url
        );
        assert!(elapsed_us < 2_000, "search took {elapsed_us} us");
    }
}
