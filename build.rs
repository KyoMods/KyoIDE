fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(feature = "czsign")]
    if std::env::var("CARGO_CFG_UNIX").is_ok() {
        compile_czsign();
    }
}

#[cfg(feature = "czsign")]
fn compile_czsign() {
    use std::env;
    use std::path::Path;

    let root = Path::new("vendor/czsign");
    if !root.join("include/CZsign.h").exists() {
        panic!("vendor/czsign/include/CZsign.h is missing");
    }

    let c_files = [
        "zsign/third-party/minizip/ioapi.c",
        "zsign/third-party/minizip/unzip.c",
        "zsign/third-party/minizip/zip.c",
    ];
    let cpp_files = [
        "bridge.cpp",
        "keys.cpp",
        "unpack.cpp",
        "zsign/archo.cpp",
        "zsign/bundle.cpp",
        "zsign/macho.cpp",
        "zsign/openssl.cpp",
        "zsign/signing.cpp",
        "zsign/common/archive.cpp",
        "zsign/common/fs.cpp",
        "zsign/common/json.cpp",
        "zsign/common/log.cpp",
        "zsign/common/sha.cpp",
        "zsign/common/util.cpp",
        "zsign/common/vfs.cpp",
        "zsign/common/zipindex.cpp",
    ];

    println!("cargo:rerun-if-changed=vendor/czsign/include/CZsign.h");
    for rel in c_files.iter().chain(cpp_files.iter()) {
        println!("cargo:rerun-if-changed=vendor/czsign/{rel}");
    }

    let includes = [
        root.join("include"),
        root.join("zsign"),
        root.join("zsign/common"),
    ];

    let mut c_build = cc::Build::new();
    for inc in &includes {
        c_build.include(inc);
    }
    c_build.warnings(false);
    for rel in c_files {
        c_build.file(root.join(rel));
    }
    c_build.compile("czsign_minizip");

    let mut cpp_build = cc::Build::new();
    cpp_build.cpp(true).std("c++17").warnings(false);
    for inc in &includes {
        cpp_build.include(inc);
    }
    for rel in cpp_files {
        cpp_build.file(root.join(rel));
    }
    cpp_build.compile("czsign_core");

    println!("cargo:rustc-link-lib=crypto");
    println!("cargo:rustc-link-lib=z");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-lib=compression");
    }
}
