//! esp-hal's linker scripts; a seed bundle for an emulated C6 (whose flash
//! QEMU cannot read back; see `store::open`): the JSON files and the HTTPS
//! front's certificate and key in `UCORE_SEED_DIR`, embedded as they are;
//! and, with the `https` feature, the front's C side.

use std::fmt::Write as _;

fn main() {
    println!("cargo:rustc-link-arg=-Tlinkall.x");
    for var in ["UCORE_SEED_DIR", "UCORE_COMMIT"] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    let mut seed = String::from("pub static SEED: &[(&str, &[u8])] = &[\n");
    if let Some(dir) = std::env::var_os("UCORE_SEED_DIR") {
        println!("cargo:rerun-if-changed={}", std::path::Path::new(&dir).display());
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .expect("UCORE_SEED_DIR is a directory")
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.ends_with(".json") || name == "tls.der" || name == "tls.key"
            })
            .collect();
        names.sort_by_key(|e| e.file_name());
        for e in names {
            let path = e.path();
            println!("cargo:rerun-if-changed={}", path.display());
            let name = e.file_name().into_string().expect("an ASCII file name");
            writeln!(seed, "    ({name:?}, include_bytes!({:?})),", path.canonicalize().unwrap()).unwrap();
        }
    }
    seed.push_str("];\n");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("seed.rs");
    std::fs::write(out, seed).unwrap();

    if std::env::var_os("CARGO_FEATURE_HTTPS").is_some() {
        https();
    }
}

/// The HTTPS front: tls/front.c and the part of BearSSL it uses, with a C
/// compiler for the chip. Espressif's GCC by its usual name unless
/// `CC_<target>` (or `CC`) says otherwise: espup installs the Xtensa one, and
/// with `--esp-riscv-gcc` the RISC-V one; clang does as well. Only what is
/// called stays: the link drops the rest of every file (--gc-sections).
fn https() {
    let target = std::env::var("TARGET").unwrap();
    let mut b = cc::Build::new();
    let var = format!("CC_{}", target.replace('-', "_"));
    println!("cargo:rerun-if-env-changed={var}");
    println!("cargo:rerun-if-env-changed=CC");
    if std::env::var_os(&var).is_none() && std::env::var_os("CC").is_none() {
        match target.as_str() {
            t if t.starts_with("xtensa-esp32s3") => {
                b.compiler("xtensa-esp32s3-elf-gcc");
            }
            t if t.starts_with("riscv32") => {
                b.compiler("riscv32-esp-elf-gcc");
            }
            _ => {}
        }
    }
    if target.starts_with("xtensa") {
        // Calls further than the instruction reaches, as Espressif builds.
        b.flag("-mlongcalls");
    }
    let dir = std::path::Path::new("bearssl");
    // tls/libc first: the few libc declarations BearSSL needs, whatever the
    // compiler brings.
    b.include("tls/libc")
        .include(dir.join("inc"))
        .include(dir.join("src"))
        .opt_level_str("s")
        .flag("-ffunction-sections")
        .flag("-fdata-sections")
        // No unwinding through C: its tables would be flash for nothing.
        .flag("-fno-unwind-tables")
        .flag("-fno-asynchronous-unwind-tables")
        .warnings(false)
        // No operating system to ask for randomness or the time: the chip
        // seeds every connection, and no certificate's dates are checked.
        .define("BR_USE_URANDOM", "0")
        .define("BR_USE_GETENTROPY", "0")
        .define("BR_USE_WIN32_RAND", "0")
        .define("BR_RDRAND", "0")
        .define("BR_USE_UNIX_TIME", "0")
        .define("BR_USE_WIN32_TIME", "0")
        .file("tls/front.c");
    let mut files = Vec::new();
    collect(&dir.join("src"), &mut files);
    files.sort();
    for f in &files {
        b.file(f);
    }
    println!("cargo:rerun-if-changed=tls");
    println!("cargo:rerun-if-changed=bearssl");
    b.compile("ucore_https");
}

fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
        let p = e.path();
        if p.is_dir() {
            collect(&p, out);
        } else if p.extension().is_some_and(|x| x == "c") {
            out.push(p);
        }
    }
}
