fn main() {
    println!("cargo:rerun-if-changed=installer/GameCompress.res");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let path = std::env::current_dir()
            .unwrap()
            .join("installer/GameCompress.res");
        println!("cargo:rustc-link-arg={}", path.display());
    }
}
