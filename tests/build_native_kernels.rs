//! Regression tests for `build.rs`'s `native-kernels` target validation,
//! cross-compilation `CC`/`AR` precedence, and Clang `--target` handling.
//!
//! CI runs `cargo test --all-targets` without enabling `native-kernels`, so
//! exercising the build-script planner directly keeps these paths covered on
//! every platform.

// Included textually so tests can reach the private `main`.
#[allow(dead_code)]
mod build_script {
    include!("../build.rs");

    pub(super) fn run_main() {
        main();
    }
}

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Output};

use build_script::{is_clang, plan_native_kernels};

fn env_map(pairs: &[(&str, &str)]) -> impl FnMut(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |var: &str| map.get(var).cloned()
}

/// Marks a child test process that runs the build script's `main`.
const RUN_MAIN: &str = "RUSTXNG_TEST_RUN_BUILD_MAIN";

#[test]
fn build_main_child() {
    if std::env::var_os(RUN_MAIN).is_some() {
        build_script::run_main();
    }
}

/// Runs `main` in a child process with the environment Cargo would provide.
fn run_build_main(arch: &str, os: &str, ptr_width: &str, target: &str) -> Output {
    let suffix = target.replace('-', "_");
    Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", "build_main_child", "--nocapture"])
        .env(RUN_MAIN, "1")
        .env("CARGO_FEATURE_NATIVE_KERNELS", "1")
        .env("CARGO_CFG_TARGET_ARCH", arch)
        .env("CARGO_CFG_TARGET_OS", os)
        .env("CARGO_CFG_TARGET_POINTER_WIDTH", ptr_width)
        .env("HOST", "x86_64-unknown-linux-gnu")
        .env("TARGET", target)
        .env("OUT_DIR", env!("CARGO_TARGET_TMPDIR"))
        // No-op tools: only target selection is under test.
        .env(format!("CC_{suffix}"), "true")
        .env(format!("AR_{suffix}"), "true")
        .output()
        .expect("run build script child")
}

// `true` as compiler and archiver needs a Unix host.
#[cfg(unix)]
#[test]
fn build_main_selects_kernels_for_supported_linux_targets() {
    const AVX2: &str = "native/asm/kernels_avx2_fma.S";
    const NEON: &str = "native/asm/kernels_aarch64_neon.S";
    for (arch, target, kernels, other) in [
        ("x86_64", "x86_64-unknown-linux-gnu", AVX2, NEON),
        ("aarch64", "aarch64-unknown-linux-gnu", NEON, AVX2),
    ] {
        let output = run_build_main(arch, "linux", "64", target);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{target}: {stderr}");
        assert!(
            stdout.contains("cargo:rustc-link-lib=static=native_kernels"),
            "{target}: {stdout}"
        );
        assert!(stdout.contains(kernels), "{target}: {stdout}");
        assert!(!stdout.contains(other), "{target}: {stdout}");
    }
}

#[test]
fn build_main_rejects_unsupported_targets() {
    for (arch, os, ptr_width, target) in [
        ("aarch64", "macos", "64", "aarch64-apple-darwin"),
        ("aarch64", "windows", "64", "aarch64-pc-windows-msvc"),
        ("aarch64", "linux", "32", "aarch64-unknown-linux-gnu_ilp32"),
        ("riscv64", "linux", "64", "riscv64gc-unknown-linux-gnu"),
    ] {
        let output = run_build_main(arch, os, ptr_width, target);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let log = format!("{stdout}{stderr}");
        assert!(!output.status.success(), "{target} must be rejected");
        assert!(log.contains("or aarch64 Linux"), "{target}: {log}");
    }
}

/// `main` routes aarch64 Linux around this planner, which is x86_64-only.
#[test]
fn x86_64_planner_rejects_other_targets() {
    for (arch, os, ptr_width, target) in [
        ("x86_64", "linux", "32", "x86_64-unknown-linux-gnux32"),
        ("x86_64", "macos", "64", "x86_64-apple-darwin"),
        ("x86_64", "windows", "64", "x86_64-pc-windows-msvc"),
        ("riscv64", "linux", "64", "riscv64gc-unknown-linux-gnu"),
    ] {
        let err = plan_native_kernels(
            arch,
            os,
            ptr_width,
            "x86_64-unknown-linux-gnu",
            target,
            Path::new("/tmp/out"),
            env_map(&[]),
        )
        .expect_err("unsupported target must be rejected");
        assert!(
            err.contains("64-bit x86_64 Linux target"),
            "unexpected error for {target}: {err}"
        );
    }
}

#[test]
fn native_build_defaults_to_cc_and_ar_with_fpic_and_no_target_flag() {
    let plan = plan_native_kernels(
        "x86_64",
        "linux",
        "64",
        "x86_64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        Path::new("/tmp/out"),
        env_map(&[("CC", "   "), ("AR", "")]),
    )
    .expect("native build plan");

    assert_eq!(plan.cc, "cc");
    assert_eq!(plan.ar, "ar");
    assert!(plan.c_args.iter().any(|arg| arg == "-fPIC"));
    assert!(plan.asm_args.iter().any(|arg| arg == "-fPIC"));
    assert!(!plan.c_args.iter().any(|arg| arg.starts_with("--target=")));
    assert!(!plan.asm_args.iter().any(|arg| arg.starts_with("--target=")));
    assert_eq!(
        plan.rerun_env,
        vec![
            "CC_x86_64_unknown_linux_gnu",
            "TARGET_CC",
            "CC",
            "AR_x86_64_unknown_linux_gnu",
            "TARGET_AR",
            "AR",
        ]
    );
}

#[test]
fn native_clang_does_not_add_cross_target_flag() {
    let plan = plan_native_kernels(
        "x86_64",
        "linux",
        "64",
        "x86_64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        Path::new("/tmp/out"),
        env_map(&[("CC", "clang")]),
    )
    .expect("native clang plan");

    assert_eq!(plan.cc, "clang");
    assert!(!plan.c_args.iter().any(|arg| arg.starts_with("--target=")));
    assert!(!plan.asm_args.iter().any(|arg| arg.starts_with("--target=")));
}

#[test]
fn cross_compile_requires_an_explicit_compiler() {
    let err = plan_native_kernels(
        "x86_64",
        "linux",
        "64",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        Path::new("/tmp/out"),
        env_map(&[]),
    )
    .expect_err("cross-compile without CC must fail");

    assert!(err.contains("CC_x86_64_unknown_linux_gnu"), "{err}");
    assert!(err.contains("TARGET_CC"), "{err}");
}

#[test]
fn cross_compile_respects_cc_and_ar_env_precedence() {
    let target = "x86_64-unknown-linux-musl";

    // Target-specific env var wins over TARGET_* and generic CC/AR.
    let plan = plan_native_kernels(
        "x86_64",
        "linux",
        "64",
        "aarch64-unknown-linux-gnu",
        target,
        Path::new("/tmp/out"),
        env_map(&[
            ("CC_x86_64_unknown_linux_musl", "x86_64-linux-musl-gcc"),
            ("TARGET_CC", "clang"),
            ("CC", "gcc"),
            ("AR_x86_64_unknown_linux_musl", "x86_64-linux-musl-ar"),
            ("TARGET_AR", "llvm-ar"),
            ("AR", "ar"),
        ]),
    )
    .expect("target-scoped cross plan");
    assert_eq!(plan.cc, "x86_64-linux-musl-gcc");
    assert_eq!(plan.ar, "x86_64-linux-musl-ar");
    // Cross-GCC uses its triplet binary and must not receive `--target=`.
    assert!(!plan.c_args.iter().any(|arg| arg.starts_with("--target=")));
    assert!(!plan.asm_args.iter().any(|arg| arg.starts_with("--target=")));

    // TARGET_CC / TARGET_AR win over plain CC / AR when target-specific vars are unset.
    let plan = plan_native_kernels(
        "x86_64",
        "linux",
        "64",
        "aarch64-apple-darwin",
        target,
        Path::new("/tmp/out"),
        env_map(&[
            ("TARGET_CC", "/usr/bin/clang-18"),
            ("CC", "gcc"),
            ("TARGET_AR", "llvm-ar"),
            ("AR", "ar"),
        ]),
    )
    .expect("TARGET_CC cross plan");
    assert_eq!(plan.cc, "/usr/bin/clang-18");
    assert_eq!(plan.ar, "llvm-ar");
    assert_eq!(
        plan.c_args.first().map(String::as_str),
        Some("--target=x86_64-unknown-linux-musl")
    );
    assert_eq!(
        plan.asm_args.first().map(String::as_str),
        Some("--target=x86_64-unknown-linux-musl")
    );

    // Blank higher-precedence vars fall through to plain CC/AR and default `ar`.
    let plan = plan_native_kernels(
        "x86_64",
        "linux",
        "64",
        "aarch64-unknown-linux-gnu",
        target,
        Path::new("/tmp/out"),
        env_map(&[
            ("CC_x86_64_unknown_linux_musl", "  "),
            ("TARGET_CC", ""),
            ("CC", "clang"),
            ("AR_x86_64_unknown_linux_musl", ""),
            ("TARGET_AR", "   "),
        ]),
    )
    .expect("plain CC fallback cross plan");
    assert_eq!(plan.cc, "clang");
    assert_eq!(plan.ar, "ar");
    assert_eq!(
        plan.c_args.first().map(String::as_str),
        Some("--target=x86_64-unknown-linux-musl")
    );
    assert_eq!(
        plan.asm_args.first().map(String::as_str),
        Some("--target=x86_64-unknown-linux-musl")
    );
}

#[test]
fn clang_detection_and_cross_target_flag_handle_paths_versions_and_windows_suffix() {
    for compiler in [
        "clang",
        "/usr/bin/clang",
        "clang-18",
        "/opt/llvm/bin/clang-22",
        r"C:\LLVM\bin\clang.exe",
        r"C:\LLVM\bin\clang-19.exe",
    ] {
        assert!(is_clang(compiler), "expected clang match for {compiler}");
        let plan = plan_native_kernels(
            "x86_64",
            "linux",
            "64",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            Path::new("/tmp/out"),
            env_map(&[("CC", compiler)]),
        )
        .expect("clang cross plan");
        assert_eq!(
            plan.c_args.first().map(String::as_str),
            Some("--target=x86_64-unknown-linux-gnu")
        );
        assert_eq!(
            plan.asm_args.first().map(String::as_str),
            Some("--target=x86_64-unknown-linux-gnu")
        );
    }

    for compiler in ["cc", "gcc", "x86_64-linux-gnu-gcc", "/usr/bin/gcc-14"] {
        assert!(
            !is_clang(compiler),
            "did not expect clang match for {compiler}"
        );
    }
}
