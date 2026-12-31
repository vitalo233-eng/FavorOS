//! What the boxes of programs for PCs have besides their distribution's packages: the driver of the
//! device's graphics chip and the 32-bit libraries.
//!
//! Mesa of the distributions is built for PCs without the driver of Adreno. Ours lies in the
//! translator's folder (`os-builder/arm64/build-mesa-x86.sh`), which every such box sees; the
//! box's loader is told to look there first. Nothing of the box's own packages is replaced, so
//! they update as usual.

use crate::machine::TRANSLATOR;
use std::fs;
use std::path::Path;

const LOADER: &str = "etc/ld.so.conf.d/00-favoros-graphics.conf";
/// (folder of ours, name of the processor in the Vulkan loader's files)
const PARTS: [(&str, &str); 2] = [("64", "x86_64"), ("32", "i686")];

/// Brings the box in line with the device. True: its library cache must be made again. As root.
pub fn sync_graphics(root: &Path, adreno: bool) -> bool {
    let ours = |bits: &str| format!("{TRANSLATOR}/mesa/{bits}");
    let mut changed = put(&root.join(LOADER), adreno.then(|| PARTS.map(|(bits, _)| ours(bits) + "\n").concat()));
    for (bits, arch) in PARTS {
        let icd = root.join(format!("usr/share/vulkan/icd.d/favoros_adreno.{arch}.json"));
        let lib = ours(bits) + "/libvulkan_freedreno.so";
        let text = format!("{{\"file_format_version\": \"1.0.1\", \"ICD\": {{\"api_version\": \"1.4.0\", \"library_arch\": \"{bits}\", \"library_path\": \"{lib}\"}}}}\n");
        changed |= put(&icd, adreno.then_some(text));
    }
    changed
}

/// The translator reads /proc, and sandboxes made by programs of the box (GTK's image loaders) have
/// none: GTK then ends the program at its first icon. A wrapper before `bwrap` in PATH adds it;
/// what the program asks for itself comes later and wins.
pub fn sync_sandboxes(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let file = root.join("usr/local/bin/bwrap");
    let text = "#!/bin/sh\n\
        # Written by FavorOS: programs run through the translator need /proc in every sandbox.\n\
        [ -x /usr/bin/bwrap ] || { echo \"bwrap: not found\" >&2; exit 127; }\n\
        exec /usr/bin/bwrap --proc /proc \"$@\"\n";
    if put(&file, Some(text.to_string())) {
        let _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o755));
    }
}

/// Writes the file, or removes it for `None`. Whether anything changed.
fn put(path: &Path, text: Option<String>) -> bool {
    match text {
        Some(t) if fs::read_to_string(path).ok().as_deref() == Some(t.as_str()) => false,
        Some(t) => {
            let _ = path.parent().map(fs::create_dir_all);
            fs::write(path, t).is_ok()
        }
        None => fs::remove_file(path).is_ok(),
    }
}

/// Lets the package manager of a box install 32-bit packages too (Fedora's always does).
pub fn allow_32bit(root: &Path, kind: &str) {
    match kind {
        "ubuntu" => {
            let list = root.join("var/lib/dpkg/arch");
            let text = fs::read_to_string(&list).unwrap_or_default();
            if !text.lines().any(|l| l == "i386") {
                let own = if text.trim().is_empty() { "amd64\n".to_string() } else { text };
                let _ = fs::write(&list, own.trim_end().to_string() + "\ni386\n");
            }
        }
        "arch" => {
            let conf = root.join("etc/pacman.conf");
            if let Ok(t) = fs::read_to_string(&conf) {
                if !t.lines().any(|l| l.trim() == "[multilib]") {
                    let _ = fs::write(&conf, t.trim_end().to_string() + "\n\n[multilib]\nInclude = /etc/pacman.d/mirrorlist\n");
                }
            }
        }
        _ => {}
    }
}

/// Whether some package has brought 32-bit graphics, which then needs the rest of the set.
pub fn has_32bit_graphics(root: &Path) -> bool {
    ["usr/lib/i386-linux-gnu/libGLX_mesa.so.0", "usr/lib32/libGLX_mesa.so.0", "usr/lib/libGLX_mesa.so.0"]
        .iter()
        .any(|p| program_bits(&root.join(p)) == Some(32))
}

/// 32 or 64 for a program or library.
pub fn program_bits(path: &Path) -> Option<u32> {
    use std::io::Read;
    let mut h = [0u8; 5];
    fs::File::open(path).ok()?.read_exact(&mut h).ok()?;
    (&h[..4] == b"\x7fELF").then_some(if h[4] == 1 { 32 } else { 64 })
}

/// The command that installs what 32-bit programs with a window count on, our driver included.
pub fn install_32bit(kind: &str) -> &'static str {
    match kind {
        "ubuntu" => {
            r#"apt-get update -qq
AVAIL=""
for p in libc6 libstdc++6 libatomic1 zlib1g libzstd1 libexpat1 libudev1 libdrm2 libgl1 libgles2 libegl1 libglx-mesa0 libegl-mesa0 libgbm1 \
libvulkan1 mesa-vulkan-drivers libx11-6 libx11-xcb1 libxext6 libxxf86vm1 libxcb-keysyms1 libxcb-dri3-0 libxcb-present0 libxcb-randr0 \
libxcb-sync1 libxcb-xfixes0 libxcb-shm0 libxshmfence1 libxrandr2 libxi6 libxcursor1 libxinerama1 libxss1 libwayland-client0 libwayland-egl1 \
libpulse0 libasound2t64 libasound2-plugins libfontconfig1 libfreetype6 libdbus-1-3 libnss3 libgtk-3-0t64; do
    if apt-cache show "$p:i386" >/dev/null 2>&1; then AVAIL="$AVAIL $p:i386"; fi
done
[ -n "$AVAIL" ] && DEBIAN_FRONTEND=noninteractive apt-get install -y -q $AVAIL"#
        }
        "fedora" => {
            "dnf install -y --skip-unavailable glibc.i686 libstdc++.i686 libatomic.i686 zlib-ng-compat.i686 libzstd.i686 expat.i686 systemd-libs.i686 \
libdrm.i686 mesa-libGL.i686 libglvnd-gles.i686 mesa-libEGL.i686 mesa-libgbm.i686 mesa-dri-drivers.i686 mesa-vulkan-drivers.i686 vulkan-loader.i686 libX11.i686 libX11-xcb.i686 libXext.i686 \
libXxf86vm.i686 xcb-util-keysyms.i686 libxshmfence.i686 libXrandr.i686 libXi.i686 libXcursor.i686 libXinerama.i686 libXScrnSaver.i686 \
libwayland-client.i686 libwayland-egl.i686 pulseaudio-libs.i686 alsa-lib.i686 alsa-plugins-pulseaudio.i686 fontconfig.i686 freetype.i686 nss.i686 gtk3.i686"
        }
        _ => {
            "pacman -Sy --noconfirm --needed lib32-glibc lib32-gcc-libs lib32-zlib lib32-zstd lib32-expat lib32-systemd lib32-libdrm lib32-mesa \
lib32-libglvnd lib32-vulkan-icd-loader lib32-libx11 lib32-libxext lib32-libxxf86vm lib32-xcb-util-keysyms lib32-libxshmfence lib32-libxrandr lib32-libxi \
lib32-libxcursor lib32-libxinerama lib32-libxss lib32-wayland lib32-libpulse lib32-alsa-lib lib32-alsa-plugins lib32-fontconfig lib32-freetype2 lib32-nss lib32-gtk3"
        }
    }
}

/// The AUR package builder of a translated box leaves out work that is of no use here: looking for
/// debug data in every file (one translated program for each) and packing what is unpacked at once.
pub fn quick_packages(root: &Path) {
    let dir = root.join("etc/makepkg.conf.d");
    let text = "OPTIONS+=(!strip !debug)\nPKGEXT='.pkg.tar'\n";
    let file = dir.join("favoros.conf");
    if fs::read_to_string(&file).is_ok_and(|old| old == text) {
        return;
    }
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(&file, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_box_finds_our_driver_only_on_adreno() {
        let t = tempfile::tempdir().unwrap();
        assert!(!sync_graphics(t.path(), false));
        assert!(sync_graphics(t.path(), true));
        assert!(!sync_graphics(t.path(), true));
        let conf = fs::read_to_string(t.path().join(LOADER)).unwrap();
        assert_eq!(conf, "/usr/lib/favoros/x86/mesa/64\n/usr/lib/favoros/x86/mesa/32\n");
        let icd = fs::read_to_string(t.path().join("usr/share/vulkan/icd.d/favoros_adreno.i686.json")).unwrap();
        assert!(icd.contains("\"library_path\": \"/usr/lib/favoros/x86/mesa/32/libvulkan_freedreno.so\""), "{icd}");
        assert!(sync_graphics(t.path(), false) && !t.path().join(LOADER).exists());
    }

    #[test]
    fn sandboxes_of_the_box_get_proc() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        sync_sandboxes(t.path());
        let file = t.path().join("usr/local/bin/bwrap");
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("#!/bin/sh\n# ") && text.ends_with("exec /usr/bin/bwrap --proc /proc \"$@\"\n"), "{text}");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn package_managers_learn_of_32_bits_once() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("var/lib/dpkg")).unwrap();
        fs::create_dir_all(t.path().join("etc")).unwrap();
        fs::write(t.path().join("etc/pacman.conf"), "[options]\n#[multilib]\n[core]\n").unwrap();
        for _ in 0..2 {
            allow_32bit(t.path(), "ubuntu");
            allow_32bit(t.path(), "arch");
        }
        assert_eq!(fs::read_to_string(t.path().join("var/lib/dpkg/arch")).unwrap(), "amd64\ni386\n");
        let conf = fs::read_to_string(t.path().join("etc/pacman.conf")).unwrap();
        assert_eq!(conf.lines().filter(|l| *l == "[multilib]").count(), 1, "{conf}");
    }

    #[test]
    fn a_32_bit_program_is_told_from_a_64_bit_one() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("p");
        fs::write(&p, b"\x7fELF\x01").unwrap();
        assert_eq!(program_bits(&p), Some(32));
        fs::write(&p, b"\x7fELF\x02").unwrap();
        assert_eq!(program_bits(&p), Some(64));
        fs::write(&p, b"#!/bin/sh").unwrap();
        assert_eq!(program_bits(&p), None);
    }
}
