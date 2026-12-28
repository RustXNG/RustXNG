use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(cmd: &mut Command) {
    let prog = cmd.get_program().to_string_lossy().into_owned();
    match cmd.status() {
        Ok(s) if s.success() => {}
        other => panic!("`{prog}` failed: {other:?}"),
    }
}

fn compile_c(cc: &str, src: &Path, obj: &Path, extra: &[&str]) {
    let mut cmd = Command::new(cc);
    cmd.args(["-O3", "-fPIC", "-std=c11", "-Wall", "-Wextra", "-c"]);
    cmd.args(extra);
    cmd.arg(src).arg("-o").arg(obj);
    run(&mut cmd);
}

fn compile_asm(cc: &str, src: &Path, obj: &Path) {
    let mut cmd = Command::new(cc);
    cmd.args(["-O3", "-fPIC", "-c"]).arg(src).arg("-o").arg(obj);
    run(&mut cmd);
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let native_dir = manifest_dir.join("../../native");
    let c_dir = native_dir.join("c");
    let asm_dir = native_dir.join("asm");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let cc = env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let ar = env::var("AR").unwrap_or_else(|_| "ar".to_owned());
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let x86_64_linux = arch == "x86_64" && os == "linux";
    let aarch64_linux = arch == "aarch64" && os == "linux";

    println!("cargo:rerun-if-changed=build.rs");

    let mut objects = Vec::new();
    let inc_flag = format!("-I{}", c_dir.display());

    let c_files: &[(&str, &[&str])] = &[
        ("kernels.c", if x86_64_linux { &["-mavx2", "-mfma"] } else { &[] }),
        ("text_url.c", &[]),
        ("sha256_pow.c", &[]),
        ("guard_sqlite.c", &[]),
        ("http_multi.c", &[]),
    ];

    for (name, extra) in c_files {
        let src = c_dir.join(name);
        println!("cargo:rerun-if-changed={}", src.display());
        let obj = out_dir.join(format!("c_{}.o", name.trim_end_matches(".c")));
        let mut flags = vec![inc_flag.as_str()];
        flags.extend_from_slice(extra);
        compile_c(&cc, &src, &obj, &flags);
        objects.push(obj);
    }

    for hdr in [
        "rxng_native.h",
        "guard_sqlite.h",
        "http_multi.h",
        "curl_abi_fallback.h",
    ] {
        println!("cargo:rerun-if-changed={}", c_dir.join(hdr).display());
    }

    if x86_64_linux {
        for name in ["kernels_avx2_fma.S", "text_simd.S", "sha256_pow.S"] {
            let src = asm_dir.join(name);
            println!("cargo:rerun-if-changed={}", src.display());
            let obj = out_dir.join(format!("asm_{}.o", name.trim_end_matches(".S")));
            compile_asm(&cc, &src, &obj);
            objects.push(obj);
        }
    }

    if aarch64_linux {
        let src = asm_dir.join("kernels_aarch64_neon.S");
        println!("cargo:rerun-if-changed={}", src.display());
        let obj = out_dir.join("asm_kernels_aarch64_neon.o");
        compile_asm(&cc, &src, &obj);
        objects.push(obj);
    }

    let lib = out_dir.join("librxng_native.a");
    let _ = std::fs::remove_file(&lib);
    let mut ar_cmd = Command::new(&ar);
    ar_cmd.arg("rcs").arg(&lib);
    for obj in &objects {
        ar_cmd.arg(obj);
    }
    run(&mut ar_cmd);

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=rxng_native");
    println!("cargo:rustc-link-lib=dl");
    println!("cargo:rustc-link-lib=pthread");
}
