fn main() {
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let config = slint_build::CompilerConfiguration::new()
        .with_library_paths(std::collections::HashMap::from([
            ("favor".to_string(), dir.join("../favor-ui/ui/lib.slint")),
            // Password fields and questions look the same in Passwords.
            ("parts".to_string(), dir.join("../favor-vault/ui/parts.slint")),
        ]))
        .with_bundled_translations("po")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/settings.slint", config).expect("compile ui/settings.slint");
}
