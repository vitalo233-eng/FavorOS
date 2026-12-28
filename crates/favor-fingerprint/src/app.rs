//! Applications of the older kind (QSEE), started through the loader service of QTEE.

use crate::tee::{Arg, Memory, Object, Tee, TeeError};

const LOADER: u32 = 122;

const NOT_LOADED: i32 = 23;

fn loader_error(code: i32) -> &'static str {
    match code {
        10 => "invalid buffer",
        11 => "older than what the device has already run",
        12 => "signature",
        13 => "metadata",
        14 => "too many applications",
        15 => "no name in the metadata",
        16 => "loaded already",
        17 => "no such embedded image",
        18 => "no memory in the secure world",
        19 => "no room for applications in the secure world",
        20 => "credentials not understood",
        21 => "client not trusted",
        22 => "application blocked",
        23 => "not loaded",
        24 => "another kind of application",
        25 => "name too long",
        26 => "architecture not supported",
        27 => "this system may not load it",
        28 => "loading of the ELF file",
        _ => "unknown error",
    }
}

/// Who else holds a TEE device open. Listeners (files, RPMB) are common to all of QTEE: with one
/// of another program running, an application could write although nothing here lets it.
pub fn others() -> Vec<String> {
    let me = std::process::id().to_string();
    let mut found = Vec::new();
    for p in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let pid = p.file_name().to_string_lossy().into_owned();
        if pid == me || !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let holds = std::fs::read_dir(p.path().join("fd")).into_iter().flatten().flatten().any(|f| {
            std::fs::read_link(f.path()).is_ok_and(|t| {
                t.to_string_lossy().strip_prefix("/dev/tee").is_some_and(|r| r.trim_start_matches("priv").parse::<u8>().is_ok())
            })
        });
        if holds {
            let name = std::fs::read_to_string(p.path().join("comm")).unwrap_or_default();
            found.push(format!("{} ({pid})", name.trim()));
        }
    }
    found
}

/// A running application. Unloaded with [`App::unload`] or when it goes.
pub struct App {
    object: Object,
    wide: bool,
    loaded: bool,
    /// What the application was obtained through.
    _from: [Object; 2],
}

impl App {
    /// Starts the application, or takes the one left over from an earlier run. `image` is read
    /// only when it is needed.
    pub fn start(tee: &std::sync::Arc<Tee>, name: &str, wide: bool, image: impl FnOnce() -> std::io::Result<Vec<u8>>) -> Result<Self, TeeError> {
        let client = tee.client()?;
        let loader = client.get("application loader", 0, &mut [Arg::In(&LOADER.to_ne_bytes()), Arg::New])?;
        let explained = |r: Result<Object, TeeError>| match r {
            Err(TeeError::Refused(what, code)) if code >= 10 => {
                Err(TeeError::Other(format!("{what} of {name}: {} (error {code})", loader_error(code))))
            }
            r => r,
        };
        let mut arch = [0; 4];
        match loader.get("search", 2, &mut [Arg::In(name.as_bytes()), Arg::Out(&mut arch, 0), Arg::New]) {
            Err(TeeError::Refused(_, NOT_LOADED)) => {}
            r => return Ok(Self { object: explained(r)?, wide, loaded: true, _from: [loader, client] }),
        }
        let image = image().map_err(|e| TeeError::Io("application image", e))?;
        let mut memory = tee.memory(image.len())?;
        memory.write(0, &image);
        let object = explained(loader.get(
            "loading",
            0,
            &mut [Arg::In(name.as_bytes()), Arg::Memory(Some(&memory)), Arg::New],
        ))?;
        Ok(Self { object, wide, loaded: true, _from: [loader, client] })
    }

    pub fn memory(&self, size: usize) -> Result<Memory, TeeError> {
        self.object.tee().memory(size)
    }

    /// One request. The secure world writes the 32-bit address of each `memory` into the request
    /// at the offset given with it.
    pub fn request(&self, request: &mut [u8], response: &mut [u8], memory: &[(u32, &Memory)]) -> Result<(), TeeError> {
        assert!(memory.len() <= 4);
        let (sent, empty) = (request.to_vec(), response.to_vec());
        let offsets: Vec<u8> = memory.iter().flat_map(|(at, _)| at.to_ne_bytes()).collect();
        let object = |n: usize| Arg::Memory(memory.get(n).map(|(_, m)| *m));
        let wide = u32::from(self.wide).to_ne_bytes();
        self.object
            .call(
                "request",
                0,
                &mut [
                    Arg::In(&sent),
                    Arg::In(&empty),
                    Arg::In(&offsets),
                    Arg::In(&wide),
                    Arg::Out(request, 0),
                    Arg::Out(response, 0),
                    object(0),
                    object(1),
                    object(2),
                    object(3),
                ],
            )
            .map(|_| ())
    }

    pub fn unload(mut self) -> Result<(), TeeError> {
        self.loaded = false;
        self.object.call("unloading", 2, &mut []).map(|_| ())
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if self.loaded {
            let _ = self.object.call("unloading", 2, &mut []);
        }
    }
}
