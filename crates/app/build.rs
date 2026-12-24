fn main() {
    println!("cargo::rerun-if-changed=assets");
    // The resource compiler only exists on Windows; checking from other systems does without.
    #[cfg(windows)]
    embed_resource::compile("assets/app.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
