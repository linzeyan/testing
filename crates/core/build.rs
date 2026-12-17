fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // The updater picks the release archive built for the same target.
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rustc-env=APITOOL_TARGET={target}");
}
