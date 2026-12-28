fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_library_paths(favor_ui_paths())
        .with_bundled_translations("po")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    println!("cargo:rerun-if-changed=po");
    slint_build::compile_with_config("ui/calendar.slint", config).unwrap();
}

fn favor_ui_paths() -> std::collections::HashMap<String, std::path::PathBuf> {
    let ui = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../favor-ui/ui/lib.slint");
    std::collections::HashMap::from([("favor".into(), ui)])
}
