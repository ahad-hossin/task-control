//! Links the icon and the version details into the program. `tools/app-res.ps1` makes the file.

fn main() {
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo::rustc-link-arg-bins={root}\\assets\\app.res");
    println!("cargo::rerun-if-changed=assets/app.res");
}
