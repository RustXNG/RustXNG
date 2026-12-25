use std::env;
use std::path::PathBuf;
use std::process::Command;

fn run(command: &mut Command) {
    // Compilers print diagnostics directly; only the exit status matters here.
    let program = command.get_program().to_string_lossy().into_owned();
    match command.status() {
        Ok(status) if status.success() => {}
        other => panic!("`{program}` failed: {other:?}"),
    }
}

fn env_tool(target: &str, prefix: &str) -> Option<String> {
    let target_var = format!("{prefix}_{}", target.replace('-', "_"));
    let generic_target_var = format!("TARGET_{prefix}");
    for var in [&target_var, &generic_target_var, prefix] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    for var in [target_var, generic_target_var, prefix.to_owned()] {
        if let Ok(value) = env::var(&var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn is_clang(compiler: &str) -> bool {
    let name = PathBuf::from(compiler)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    stem == "clang" || stem.starts_with("clang-")
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let target = env::var("TARGET").unwrap();
    let host = env::var("HOST").unwrap_or_default();
    println!("cargo:rustc-env=RUSTXNG_BUILD_TARGET={target}");

    // The optional linked kernels need C11 and 64-bit x86_64 AVX2+FMA assembly.
    if env::var_os("CARGO_FEATURE_NATIVE_KERNELS").is_none() {
        return;
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let ptr_width = env::var("CARGO_CFG_TARGET_POINTER_WIDTH").unwrap_or_default();
    if arch != "x86_64" || os != "linux" || ptr_width != "64" {
        panic!(
            "feature `native-kernels` requires a 64-bit x86_64 Linux target, not {arch}-{os} ({ptr_width}-bit)"
        );
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let cross = !host.is_empty() && host != target;
    let cc = match env_tool(&target, "CC") {
        Some(compiler) => compiler,
        None if cross => {
            let target_var = format!("CC_{}", target.replace('-', "_"));
            panic!(
                "cross-compiling `native-kernels` from {host} to {target} requires setting {target_var}, TARGET_CC, or CC"
            );
        }
        None => "cc".to_owned(),
    };
    let ar = env_tool(&target, "AR").unwrap_or_else(|| "ar".to_owned());
    let clang_target = (cross && is_clang(&cc)).then(|| format!("--target={target}"));

    let c_object = out_dir.join("c_kernels.o");
    let mut c_cmd = Command::new(&cc);
    if let Some(flag) = &clang_target {
        c_cmd.arg(flag);
    }
    run(c_cmd
        .args([
            "-O3", "-fPIC", "-mavx2", "-mfma", "-std=c11", "-Wall", "-Wextra", "-c",
        ])
        .arg("native/c/kernels.c")
        .arg("-o")
        .arg(&c_object));

    let asm_object = out_dir.join("asm_kernels.o");
    let mut asm_cmd = Command::new(&cc);
    if let Some(flag) = &clang_target {
        asm_cmd.arg(flag);
    }
    run(asm_cmd
        .args(["-O3", "-fPIC", "-c"])
        .arg("native/asm/kernels_avx2_fma.S")
        .arg("-o")
        .arg(&asm_object));

    // Rebuild the archive from scratch so reruns never keep stale members.
    let lib = out_dir.join("libnative_kernels.a");
    let _ = std::fs::remove_file(&lib);
    run(Command::new(&ar)
        .arg("rcs")
        .arg(&lib)
        .arg(&c_object)
        .arg(&asm_object));

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=native_kernels");
    println!("cargo:rerun-if-changed=native/c/kernels.c");
    println!("cargo:rerun-if-changed=native/asm/kernels_avx2_fma.S");
}
