fn main() {
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut config = slint_build::CompilerConfiguration::new().with_library_paths(std::collections::HashMap::from([
        ("favor".to_string(), dir.join("../favor-ui/ui/lib.slint")),
        // A password field looks the same in Passwords.
        ("parts".to_string(), dir.join("../favor-vault/ui/parts.slint")),
    ]));
    // Made by tools/i18n.py from i18n/*.tsv.
    if dir.join("po").is_dir() {
        config = config
            .with_bundled_translations("po")
            .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    }
    slint_build::compile_with_config("ui/migrate.slint", config).expect("compile ui/migrate.slint");
}
