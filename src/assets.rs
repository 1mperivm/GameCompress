//! Only asset containers are eligible for automatic folder suggestions and sampling.
pub fn asset(p: &std::path::Path) -> bool {
    matches!(
        p.extension()
            .and_then(|v| v.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "resource"
            | "resources"
            | "rpf"
            | "pak"
            | "vpk"
            | "pck"
            | "bundle"
            | "assets"
            | "utoc"
            | "ucas"
            | "archive"
            | "ytd"
            | "ydr"
            | "bsa"
            | "ba2"
            | "unity3d"
            | "vfs"
            | "big"
            | "wad"
            | "mpq"
            | "forge"
            | "ff"
            | "tfc"
            | "upk"
            | "cpk"
    )
}
