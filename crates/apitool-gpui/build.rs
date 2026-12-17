fn main() {
    let res = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/apitool.res");
    println!("cargo:rerun-if-changed={res}");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os == "windows" && env == "msvc" {
        println!("cargo:rustc-link-arg-bins={res}");
    }
}
