fn main() {
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut config = slint_build::CompilerConfiguration::new()
        .with_library_paths(std::collections::HashMap::from([(
            "favor".to_string(),
            dir.join("../favor-ui/ui/lib.slint"),
        )]))
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    // Written by the translation tool of the repository.
    println!("cargo:rerun-if-changed=po");
    if dir.join("po").is_dir() {
        config = config.with_bundled_translations("po");
    }
    slint_build::compile_with_config("ui/vault.slint", config).expect("compile ui/vault.slint");
}
