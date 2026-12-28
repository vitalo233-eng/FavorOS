fn main() {
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut config = slint_build::CompilerConfiguration::new()
        .with_library_paths(std::collections::HashMap::from([(
            "favor".to_string(),
            dir.join("../favor-ui/ui/lib.slint"),
        )]))
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    // Written by tools/i18n.py; a fresh checkout may not have it yet.
    if dir.join("po").is_dir() {
        println!("cargo:rerun-if-changed=po");
        config = config.with_bundled_translations("po");
    } else {
        println!("cargo:rerun-if-changed=.");
    }
    slint_build::compile_with_config("ui/spotlight.slint", config).expect("compile ui/spotlight.slint");
}
