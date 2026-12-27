fn main() {
    // Re-run only if build script itself changes.
    println!("cargo:rerun-if-changed=build.rs");
}
