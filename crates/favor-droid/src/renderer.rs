//! Renderers outside the container, for cards whose driver exists only for the PC (NVIDIA).
//!
//! Android draws with Mesa's "venus" driver: Vulkan commands go through a socket to a process with
//! the card's own driver, one for each program. Pictures are not copied: the renderer draws right
//! into Android's buffers. The program is virglrenderer with our patches (`os-builder/build-gpu-bridge.sh`).
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::config::UserPaths;
use crate::gpu::Cards;

/// The first image whose driver and buffers know this renderer.
const FIRST_IMAGE: u32 = 3;

fn folder() -> PathBuf {
    std::env::var_os("FAVOR_GPU_BRIDGE").map_or_else(|| PathBuf::from("/usr/libexec/favoros/gpu-bridge"), PathBuf::from)
}

/// The driver file for cards of this kernel driver, if a renderer can work for them here.
pub fn driver_file(kernel: &str, image_version: &str) -> Option<PathBuf> {
    let icd = match kernel {
        "nvidia" => Path::new("/usr/share/vulkan/icd.d/nvidia_icd.json"),
        _ => return None,
    };
    let fits = crate::config::image_number(image_version) >= FIRST_IMAGE;
    (fits && icd.exists() && Path::new("/dev/udmabuf").exists() && folder().join("virgl_test_server").exists()).then(|| icd.to_path_buf())
}

/// Starts a renderer for every card that needs one. Their process groups are to be stopped with Android.
pub fn start(paths: &UserPaths, cards: &Cards) -> Vec<u32> {
    let dir = paths.share_dir.join("gpu");
    let _ = fs::remove_dir_all(&dir);
    let mut started = Vec::new();
    for card in &cards.0 {
        let Some(icd) = &card.outside else { continue };
        match start_one(paths, &dir, &card.socket_name(), icd) {
            Ok(pid) => started.push(pid),
            Err(e) => eprintln!("[favor-droid] renderer of {}: {e}", card.id),
        }
    }
    if !started.is_empty() {
        // Buffers of large windows with 64-bit color are above the kernel's 64 MB.
        let _ = fs::write("/sys/module/udmabuf/parameters/size_limit_mb", "1024");
    }
    started
}

fn start_one(paths: &UserPaths, dir: &Path, name: &str, icd: &Path) -> Result<u32, String> {
    let bin = folder();
    let err = |e: std::io::Error| e.to_string();
    fs::create_dir_all(dir).map_err(err)?;
    // It runs as the user: a program of Android must not get further than the user's own programs.
    std::os::unix::fs::chown(dir, Some(paths.uid), Some(paths.gid)).map_err(err)?;
    let socket = dir.join(name);
    let log = fs::File::create(paths.run_dir.join(format!("gpu-{name}.log"))).map_err(err)?;
    let cache = paths.home.join(".cache/favor-droid");
    crate::access::as_user(paths, || fs::create_dir_all(&cache)).map_err(err)?;
    let mut cmd = crate::access::user_command(paths, &bin.join("virgl_test_server").to_string_lossy());
    cmd.args(["--venus", "--no-virgl", "--socket-path"])
        .arg(name)
        // The folder is closed to the user: it is entered while still root, and the socket is made by its name.
        .current_dir(dir)
        .env("LD_LIBRARY_PATH", &bin)
        .env("RENDER_SERVER_EXEC_PATH", bin.join("virgl_render_server"))
        .env("VK_DRIVER_FILES", icd)
        .env("VK_LOADER_LAYERS_DISABLE", "~all~")
        .env("__GL_SHADER_DISK_CACHE_PATH", &cache)
        .env("__GL_SHADER_DISK_CACHE_SKIP_CLEANUP", "1")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(err)?)
        .stderr(log)
        .process_group(0);
    let mut child = cmd.spawn().map_err(err)?;
    for _ in 0..200 {
        if socket.exists() {
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o666)).map_err(err)?;
            let pid = child.id();
            std::thread::spawn(move || child.wait());
            return Ok(pid);
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("ended at once ({status})"));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("no socket after two seconds".into())
}

/// Ends a renderer with everything it started.
pub fn stop(group: u32) {
    // The number may belong to another program by now.
    if !fs::read_to_string(format!("/proc/{group}/comm")).is_ok_and(|c| c.starts_with("virgl_test")) {
        return;
    }
    // SAFETY: plain system call; the number is of a group started in `start_one`.
    unsafe {
        libc::kill(-(group as libc::pid_t), libc::SIGTERM);
    }
}
