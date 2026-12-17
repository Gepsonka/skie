//! Records the target triple, which names the release archive the self-update downloads.

fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo::rustc-env=SKIE_TUI_TARGET={target}");
    println!("cargo::rerun-if-changed=build.rs");
}
