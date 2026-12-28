//! Reading and writing of the pictures. Nothing is ever overwritten by surprise.

use favor_config::tr;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage};
use std::io::{self, Cursor, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Kinds of files the open window offers.
pub const KINDS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif"];

const MAX_SIDE: u32 = 16_384;

pub fn load(path: &Path) -> Result<RgbaImage, String> {
    let bad = |e: String| tr!("Картинка не открывается: {}", "The picture does not open: {}", "Картинка не відкривається: {}", e);
    let mut r = ImageReader::open(path).and_then(ImageReader::with_guessed_format).map_err(|e| bad(e.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(1 << 30);
    r.limits(limits);
    let mut d = r.into_decoder().map_err(|e| bad(e.to_string()))?;
    let turned = d.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(d).map_err(|e| bad(e.to_string()))?;
    img.apply_orientation(turned);
    let img = img.to_rgba8();
    if img.width() == 0 || img.height() == 0 {
        return Err(bad(tr!("она пустая", "it is empty", "вона порожня")));
    }
    Ok(img)
}

/// The kind in which a file can be written back over the original.
pub fn format_of(path: &Path) -> Option<ImageFormat> {
    let head = {
        use std::io::Read;
        let mut b = Vec::new();
        std::fs::File::open(path).ok()?.take(64).read_to_end(&mut b).ok()?;
        b
    };
    // The contents, not the name: a PNG named .jpg stays a PNG.
    image::guess_format(&head).ok().filter(|f| matches!(f, ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Bmp))
}

pub fn encode(img: &RgbaImage, format: ImageFormat) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    let done = match format {
        ImageFormat::Jpeg => {
            // No transparency there: over white, as it is seen on paper.
            let flat = image::RgbImage::from_fn(img.width(), img.height(), |x, y| {
                let p = img[(x, y)];
                let a = u32::from(p[3]);
                image::Rgb([0, 1, 2].map(|i| ((u32::from(p[i]) * a + 255 * (255 - a)) / 255) as u8))
            });
            flat.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 93))
        }
        f => img.write_to(&mut out, f),
    };
    done.map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

/// Writes beside `dest` first, so a full disk or a power cut never leaves half a picture.
fn write_beside(dest: &Path, body: &[u8]) -> io::Result<PathBuf> {
    let dir = dest.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    for n in 0..100 {
        let tmp = dir.join(format!(".favor-capture-{}-{n}.tmp", std::process::id()));
        let mut f = match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = f.write_all(body).and_then(|_| f.sync_all()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        return Ok(tmp);
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// A new file with `name` in `dir`, or "name (2)"… when it is taken. Returns the file made.
pub fn save_new(dir: &Path, name: &str, body: &[u8]) -> io::Result<PathBuf> {
    let tmp = write_beside(&dir.join(name), body)?;
    for _ in 0..100 {
        let to = favor_fileops::fsops::unique_name(dir, name);
        match favor_shelf::place::rename_new(&tmp, &to) {
            Ok(()) => {
                favor_fileops::fsops::adopt_parent_owner(&to);
                return Ok(to);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Puts `body` in the place of the original, which keeps its rights.
pub fn replace(path: &Path, body: &[u8]) -> io::Result<()> {
    // Through a link the file it leads to is replaced, not the link.
    let path = path.canonicalize()?;
    let rights = std::fs::metadata(&path)?.permissions();
    let tmp = write_beside(&path, body)?;
    let done = std::fs::set_permissions(&tmp, rights).and_then(|_| std::fs::rename(&tmp, &path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.map(|_| favor_fileops::fsops::adopt_parent_owner(&path))
}

/// Whether the original may be replaced: a new file is put in its folder.
pub fn may_write(path: &Path) -> bool {
    let ok = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes()).is_ok_and(|c| {
            // SAFETY: a valid C string.
            unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
        })
    };
    path.canonicalize().is_ok_and(|p| ok(&p) && p.parent().is_some_and(ok))
}

/// The person's folder of pictures, or the home folder.
pub fn pictures_dir(home: &Path) -> PathBuf {
    favor_shelf::place::own_dir(home, "XDG_PICTURES_DIR", "Pictures")
}

/// "Screenshot.png" → "Screenshot — marked.png". Copies of copies do not pile the word up.
pub fn copy_name(path: &Path) -> String {
    let mark = tr!(" — с пометками", " — marked", " — з позначками");
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| tr!("Картинка", "Picture", "Картинка"));
    let stem = stem.split(&mark).next().unwrap_or(&stem).to_string();
    // File names are limited in bytes.
    let mut stem = stem;
    while stem.len() > 200 {
        stem.pop();
    }
    format!("{stem}{mark}.png")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Canvas, Op};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    fn picture() -> RgbaImage {
        RgbaImage::from_fn(64, 64, |x, y| image::Rgba([(x * 4) as u8, (y * 4) as u8, if (x / 2 + y / 2) % 2 == 0 { 255 } else { 0 }, 255]))
    }

    #[test]
    fn the_saved_file_has_no_hidden_or_cropped_pixels() {
        let d = tempfile::tempdir().unwrap();
        let img = picture();
        let mut c = Canvas::new(&img).unwrap();
        c.apply(&Op::Hide { rect: (0.0, 0.0, 32.0, 32.0), seed: 3 });
        c.apply(&Op::Crop { rect: (0.0, 0.0, 40.0, 40.0) });
        for f in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Bmp] {
            let p = save_new(d.path(), "a.png", &encode(&c.picture(), f).unwrap()).unwrap();
            let back = load(&p).unwrap();
            assert_eq!(back.dimensions(), (40, 40));
            // The checked blue of the original swings by 255 from square to square; a tile does not.
            let swing = (0..30).map(|x| (i32::from(back[(x, 5)][2]) - i32::from(back[(x + 2, 5)][2])).abs()).max().unwrap();
            assert!(swing < 80, "{f:?}: {swing}");
        }
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 4, "four files, no leftovers");
    }

    #[test]
    fn nothing_is_overwritten() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.png"), "old").unwrap();
        let p = save_new(d.path(), "a.png", b"new").unwrap();
        assert!(p.ends_with("a (2).png"));
        assert_eq!(std::fs::read(d.path().join("a.png")).unwrap(), b"old");
        std::fs::write(d.path().join("t"), "x").unwrap();
        assert_eq!(favor_shelf::place::rename_new(&d.path().join("t"), &p).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(save_new(&d.path().join("missing"), "a.png", b"x").is_err());
    }

    #[test]
    fn replacing_keeps_rights_links_and_the_kind() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(std::ffi::OsString::from_vec(b"na\nme \xff\".jpg".to_vec()));
        std::fs::write(&p, encode(&picture(), ImageFormat::Png).unwrap()).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert_eq!(format_of(&link), Some(ImageFormat::Png), "by the contents");
        replace(&link, b"changed").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read(&p).unwrap(), b"changed");
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(load(&p).is_err());
        assert_eq!(format_of(&p), None);
    }

    #[test]
    fn where_copies_go_when_not_beside() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(pictures_dir(d.path()), d.path());
        std::fs::create_dir_all(d.path().join("Изображения")).unwrap();
        std::fs::create_dir_all(d.path().join(".config")).unwrap();
        std::fs::write(d.path().join(".config/user-dirs.dirs"), "XDG_PICTURES_DIR=\"$HOME/Изображения\"\n").unwrap();
        assert_eq!(pictures_dir(d.path()), d.path().join("Изображения"));
        assert!(!may_write(&d.path().join("none")));
    }

    #[test]
    fn names_of_copies() {
        favor_config::i18n::set_lang("en");
        assert_eq!(copy_name(Path::new("/x/Shot 1.jpg")), "Shot 1 — marked.png");
        assert_eq!(copy_name(Path::new("/x/Shot 1 — marked (2).png")), "Shot 1 — marked.png");
        assert!(copy_name(Path::new(&"я".repeat(120))).len() < 255);
    }
}
