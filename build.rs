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

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!(
        "cargo:rustc-env=RUSTXNG_BUILD_TARGET={}",
        env::var("TARGET").unwrap()
    );

    // The optional linked kernels need C11 and x86_64 AVX2+FMA assembly.
    if env::var_os("CARGO_FEATURE_NATIVE_KERNELS").is_none() {
        return;
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if arch != "x86_64" || os != "linux" {
        panic!("feature `native-kernels` requires an x86_64 Linux target, not {arch}-{os}");
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let cc = env::var("CC").unwrap_or_else(|_| "clang".to_owned());
    let ar = env::var("AR").unwrap_or_else(|_| "ar".to_owned());

    let c_object = out_dir.join("c_kernels.o");
    run(Command::new(&cc)
        .args([
            "-O3", "-mavx2", "-mfma", "-std=c11", "-Wall", "-Wextra", "-c",
        ])
        .arg("native/c/kernels.c")
        .arg("-o")
        .arg(&c_object));

    let asm_object = out_dir.join("asm_kernels.o");
    run(Command::new(&cc)
        .args(["-O3", "-c"])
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
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=AR");
}
