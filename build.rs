use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NativeKernelsPlan {
    pub(crate) cc: String,
    pub(crate) ar: String,
    pub(crate) c_object: PathBuf,
    pub(crate) asm_object: PathBuf,
    pub(crate) lib: PathBuf,
    pub(crate) c_args: Vec<String>,
    pub(crate) asm_args: Vec<String>,
    pub(crate) rerun_env: Vec<String>,
}

fn run(command: &mut Command) {
    // Compilers print diagnostics directly; only the exit status matters here.
    let program = command.get_program().to_string_lossy().into_owned();
    match command.status() {
        Ok(status) if status.success() => {}
        other => panic!("`{program}` failed: {other:?}"),
    }
}

fn env_tool_vars(target: &str, prefix: &str) -> [String; 3] {
    [
        format!("{prefix}_{}", target.replace('-', "_")),
        format!("TARGET_{prefix}"),
        prefix.to_owned(),
    ]
}

fn resolve_tool<F>(target: &str, prefix: &str, get_env: &mut F) -> (Option<String>, [String; 3])
where
    F: FnMut(&str) -> Option<String>,
{
    let vars = env_tool_vars(target, prefix);
    let found = vars.iter().find_map(|var| {
        get_env(var).and_then(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        })
    });
    (found, vars)
}

pub(crate) fn is_clang(compiler: &str) -> bool {
    let name = compiler.rsplit(['/', '\\']).next().unwrap_or(compiler);
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    stem == "clang" || stem.starts_with("clang-")
}

pub(crate) fn plan_native_kernels<F>(
    arch: &str,
    os: &str,
    ptr_width: &str,
    host: &str,
    target: &str,
    out_dir: &Path,
    mut get_env: F,
) -> Result<NativeKernelsPlan, String>
where
    F: FnMut(&str) -> Option<String>,
{
    if arch != "x86_64" || os != "linux" || ptr_width != "64" {
        return Err(format!(
            "feature `native-kernels` requires a 64-bit x86_64 Linux target, not {arch}-{os} ({ptr_width}-bit)"
        ));
    }

    let cross = !host.is_empty() && host != target;
    let (cc_opt, cc_vars) = resolve_tool(target, "CC", &mut get_env);
    let (ar_opt, ar_vars) = resolve_tool(target, "AR", &mut get_env);

    let cc = match cc_opt {
        Some(compiler) => compiler,
        None if cross => {
            return Err(format!(
                "cross-compiling `native-kernels` from {host} to {target} requires setting {}, TARGET_CC, or CC",
                cc_vars[0]
            ));
        }
        None => "cc".to_owned(),
    };
    let ar = ar_opt.unwrap_or_else(|| "ar".to_owned());

    let c_object = out_dir.join("c_kernels.o");
    let asm_object = out_dir.join("asm_kernels.o");
    let lib = out_dir.join("libnative_kernels.a");

    let clang_target = (cross && is_clang(&cc)).then(|| format!("--target={target}"));

    let mut c_args = Vec::new();
    if let Some(flag) = &clang_target {
        c_args.push(flag.clone());
    }
    c_args.extend(
        [
            "-O3", "-fPIC", "-mavx2", "-mfma", "-std=c11", "-Wall", "-Wextra", "-c",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    c_args.push("native/c/kernels.c".to_owned());
    c_args.push("-o".to_owned());
    c_args.push(c_object.to_string_lossy().into_owned());

    let mut asm_args = Vec::new();
    if let Some(flag) = &clang_target {
        asm_args.push(flag.clone());
    }
    asm_args.extend(["-O3", "-fPIC", "-c"].into_iter().map(str::to_owned));
    asm_args.push("native/asm/kernels_avx2_fma.S".to_owned());
    asm_args.push("-o".to_owned());
    asm_args.push(asm_object.to_string_lossy().into_owned());

    let mut rerun_env = Vec::with_capacity(6);
    rerun_env.extend(cc_vars);
    rerun_env.extend(ar_vars);

    Ok(NativeKernelsPlan {
        cc,
        ar,
        c_object,
        asm_object,
        lib,
        c_args,
        asm_args,
        rerun_env,
    })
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
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let plan = plan_native_kernels(&arch, &os, &ptr_width, &host, &target, &out_dir, |var| {
        env::var(var).ok()
    })
    .unwrap_or_else(|error| panic!("{error}"));

    for var in &plan.rerun_env {
        println!("cargo:rerun-if-env-changed={var}");
    }

    run(Command::new(&plan.cc).args(&plan.c_args));
    run(Command::new(&plan.cc).args(&plan.asm_args));

    // Compile the extended C11 + AVX2/BMI2/SHA-NI ASM modules into the same static archive.
    let mut objects = vec![plan.c_object.clone(), plan.asm_object.clone()];
    let clang_target = (!host.is_empty() && host != target && is_clang(&plan.cc))
        .then(|| format!("--target={target}"));
    for (name, src) in [
        ("c_text_url.o", "native/c/text_url.c"),
        ("c_sha256_pow.o", "native/c/sha256_pow.c"),
    ] {
        let obj = out_dir.join(name);
        let mut cmd = Command::new(&plan.cc);
        if let Some(flag) = &clang_target {
            cmd.arg(flag);
        }
        cmd.args([
            "-O3",
            "-fPIC",
            "-std=c11",
            "-Wall",
            "-Wextra",
            "-Inative/c",
            "-c",
            src,
            "-o",
        ])
        .arg(&obj);
        run(&mut cmd);
        objects.push(obj);
    }
    for (name, src) in [
        ("asm_text_simd.o", "native/asm/text_simd.S"),
        ("asm_sha256_pow.o", "native/asm/sha256_pow.S"),
    ] {
        let obj = out_dir.join(name);
        let mut cmd = Command::new(&plan.cc);
        if let Some(flag) = &clang_target {
            cmd.arg(flag);
        }
        cmd.args(["-O3", "-fPIC", "-c", src, "-o"]).arg(&obj);
        run(&mut cmd);
        objects.push(obj);
    }

    // Rebuild the archive from scratch so reruns never keep stale members.
    let _ = std::fs::remove_file(&plan.lib);
    let mut ar_cmd = Command::new(&plan.ar);
    ar_cmd.arg("rcs").arg(&plan.lib);
    for obj in &objects {
        ar_cmd.arg(obj);
    }
    run(&mut ar_cmd);

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=native_kernels");
    println!("cargo:rerun-if-changed=native/c/rxng_native.h");
    println!("cargo:rerun-if-changed=native/c/kernels.c");
    println!("cargo:rerun-if-changed=native/c/text_url.c");
    println!("cargo:rerun-if-changed=native/c/sha256_pow.c");
    println!("cargo:rerun-if-changed=native/asm/kernels_avx2_fma.S");
    println!("cargo:rerun-if-changed=native/asm/text_simd.S");
    println!("cargo:rerun-if-changed=native/asm/sha256_pow.S");
}
