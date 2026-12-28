//! Zero-latency (< 0.05 ms) official documentation & Japanese public portal catalog.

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
];

pub fn search(query: &str, max_results: usize) -> Vec<RawResult> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    let q_lower = ffi::ascii_lower_str(query);
    let q_bytes = q_lower.as_bytes();

    let mut scored: Vec<(f64, &Entry)> = Vec::new();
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
        let score = anchor_hits as f64 * 3.0 + kw_hits as f64 * 1.2;
        scored.push((score, entry));
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let limit = max_results.min(4);
    scored
        .into_iter()
        .take(limit)
        .enumerate()
        .map(|(idx, (_, e))| RawResult {
            url: e.url.to_owned(),
            title: e.title.to_owned(),
            content: e.content.to_owned(),
            engine: EngineId::DocCatalog,
            position: idx + 1,
            published_date: None,
            host_hint: String::new(),
            is_second_query: false,
        })
        .collect()
}
