//! Embeds the application icon into the Windows executable.

fn main() {
    println!("cargo::rerun-if-changed=resources/skie.rc");
    println!("cargo::rerun-if-changed=../../packaging/assets/skie.ico");
    #[cfg(windows)]
    if let Err(e) =
        embed_resource::compile("resources/skie.rc", embed_resource::NONE).manifest_optional()
    {
        // A missing resource compiler must not break the build; the exe just has no icon.
        println!("cargo::warning=could not embed the Windows icon: {e}");
    }
}
