use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{env, fs};

fn sources(dir: &Path, out: &mut String) {
    for e in fs::read_dir(dir).unwrap().flatten().map(|e| e.path()) {
        if e.is_dir() { sources(&e, out) } else { *out += &fs::read_to_string(&e).unwrap() }
    }
}

fn rows(file: &Path) -> Vec<Vec<String>> {
    println!("cargo:rerun-if-changed={}", file.display());
    let text = fs::read_to_string(file).unwrap_or_default();
    text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).map(|l| l.split('\t').map(String::from).collect()).collect()
}

/// The words of this program out of the common catalogue.
fn words(root: &Path, out: &Path) {
    let mut source = String::new();
    sources(Path::new("src"), &mut source);
    let i18n = root.join("i18n");
    let languages = rows(&i18n.join("languages.tsv"));
    let mut list = format!("pub const LANGUAGES: [(&str, &str); {}] = [", languages.len());
    let mut all = format!("pub static WORDS: [&[(&str, &str)]; {}] = [", languages.len());
    for l in &languages {
        let name = l.get(2).unwrap();
        list += &format!("({:?}, {name:?}), ", l[0]);
        // As they stand in the source: \n and \" stay escaped.
        let mine: BTreeMap<_, _> = rows(&i18n.join(format!("{}.tsv", l[0]))).into_iter()
            .filter(|r| r.len() > 1 && !r[1].is_empty() && source.contains(&format!("\"{}\"", r[0]))).map(|r| (r[0].clone(), r[1].clone())).collect();
        all += "&[";
        for (en, t) in mine {
            all += &format!("(\"{en}\", \"{t}\"), ");
        }
        all += "], ";
    }
    fs::write(out.join("words.rs"), format!("{list}];\n{all}];\n")).unwrap();
}

/// The icon, the version and the manifest of the .exe.
fn resources(out: &Path) {
    println!("cargo:rerun-if-changed=data");
    let v = env::var("CARGO_PKG_VERSION").unwrap();
    let n = format!("{},0", v.split(['-', '+']).next().unwrap().replace('.', ","));
    let data = env::current_dir().unwrap().join("data");
    let rc = format!(r#"1 ICON "{0}/favor-boot.ico"
1 24 "{0}/windows.manifest"
1 VERSIONINFO
FILEVERSION {n}
PRODUCTVERSION {n}
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904B0"
  BEGIN
   VALUE "FileDescription", "Favor Boot Installer"
   VALUE "ProductName", "FavorOS"
   VALUE "FileVersion", "{v}"
   VALUE "ProductVersion", "{v}"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END
"#, data.display());
    fs::write(out.join("favor.rc"), rc).unwrap();
    let ok = std::process::Command::new("x86_64-w64-mingw32-windres").arg(out.join("favor.rc")).args(["-O", "coff", "-o"]).arg(out.join("favor.o")).status();
    assert!(ok.is_ok_and(|s| s.success()), "windres");
    println!("cargo:rustc-link-arg-bins={}", out.join("favor.o").display());
}

fn main() {
    let root = PathBuf::from("../..");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=ui");
    words(&root, &out);
    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "windows" {
        resources(&out);
    }
    // Everything inside: the program is one file.
    let config = slint_build::CompilerConfiguration::new().embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/installer.slint", config).expect("compile ui/installer.slint");
}
