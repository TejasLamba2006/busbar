//! The dashboard is embedded at compile time: say so when it is not built, and rebuild when it
//! changes.

fn main() {
    let dist = std::path::Path::new("../../web/dist");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", dist.display());
    if !dist.join("index.html").exists() {
        println!("cargo:warning=web/dist is missing, so this build has no dashboard. Run `cd web && bun install && bun run build`, then build again.");
    }
}
