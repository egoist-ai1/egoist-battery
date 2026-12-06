use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("res/app.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=EgoistBattery=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=EgoistBattery=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}
