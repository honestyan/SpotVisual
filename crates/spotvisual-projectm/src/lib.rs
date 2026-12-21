//! Optional MilkDrop-compatible visualization via libprojectM 4.
//!
//! * Default build: detection only (pkg-config + shared library lookup), used
//!   by `spotvisual doctor`. Nothing is linked.
//! * Feature `projectm`: `ffi::ProjectM`, a safe RAII wrapper over the projectM
//!   4 C API loaded at runtime with `libloading`, so a missing library is a
//!   clean error instead of a startup failure.
//!
//! * Feature `projectm`: `visualizer::spawn` runs projectM on its own thread
//!   in a headless EGL context and publishes frames through a [`Feed`].
//!
//! Verified against libprojectM 4.1.8 headers and a real Mesa (radeonsi) EGL
//! context. See README "projectM".

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use thiserror::Error;

#[cfg(feature = "projectm")]
pub mod visualizer;

/// One rendered visualizer frame: tightly packed RGBA8, bottom row first
/// (OpenGL readback order).
pub struct VisualFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Renderer-side end of the bounded visualizer bridge: a single-slot frame
/// mailbox (newest wins), a bounded PCM queue and a size request. Dropping
/// every `Feed` stops the producer thread.
#[derive(Clone)]
pub struct Feed {
    frame: Arc<Mutex<Option<VisualFrame>>>,
    size: Arc<Mutex<Option<(u32, u32)>>>,
    pcm: SyncSender<Vec<f32>>,
}

/// Producer end, owned by the visualizer thread.
pub struct FeedSource {
    frame: Arc<Mutex<Option<VisualFrame>>>,
    size: Arc<Mutex<Option<(u32, u32)>>>,
    pcm: Receiver<Vec<f32>>,
}

/// Queued PCM chunks before new audio is dropped (≈ 8 render frames).
const PCM_QUEUE: usize = 8;

pub fn feed() -> (Feed, FeedSource) {
    let frame = Arc::new(Mutex::new(None));
    let size = Arc::new(Mutex::new(None));
    let (tx, rx) = sync_channel(PCM_QUEUE);
    (
        Feed {
            frame: frame.clone(),
            size: size.clone(),
            pcm: tx,
        },
        FeedSource {
            frame,
            size,
            pcm: rx,
        },
    )
}

impl Feed {
    /// Newest frame since the last call, if any. Never blocks.
    pub fn take_frame(&self) -> Option<VisualFrame> {
        self.frame.try_lock().ok()?.take()
    }

    /// Mono samples; dropped (not queued) when the visualizer falls behind.
    pub fn push_pcm(&self, mono: Vec<f32>) {
        if !mono.is_empty() {
            let _ = self.pcm.try_send(mono);
        }
    }

    pub fn request_size(&self, width: u32, height: u32) {
        if let Ok(mut s) = self.size.lock() {
            *s = Some((width, height));
        }
    }
}

impl FeedSource {
    pub fn publish(&self, frame: VisualFrame) {
        if let Ok(mut f) = self.frame.lock() {
            *f = Some(frame);
        }
    }

    /// All queued PCM, or `None` once every `Feed` is dropped.
    pub fn drain_pcm(&self) -> Option<Vec<f32>> {
        let mut out = Vec::new();
        loop {
            match self.pcm.try_recv() {
                Ok(chunk) => out.extend(chunk),
                Err(TryRecvError::Empty) => return Some(out),
                Err(TryRecvError::Disconnected) => return None,
            }
        }
    }

    pub fn take_size_request(&self) -> Option<(u32, u32)> {
        self.size.lock().ok()?.take()
    }
}

/// Shared library names tried at runtime, newest first.
pub const LIBRARY_NAMES: [&str; 2] = ["libprojectM-4.so.4", "libprojectM-4.so"];
pub const MAX_PRESET_BYTES: u64 = 256 * 1024;

/// Original presets written for SpotVisual (same license as the project),
/// used when no preset directory is configured.
pub const BUNDLED_PRESETS: [&str; 3] = [
    include_str!("../../../assets/presets/ember-tide.milk"),
    include_str!("../../../assets/presets/neon-lattice.milk"),
    include_str!("../../../assets/presets/deep-current.milk"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    /// `pkg-config --modversion projectM-4`, if the development files exist.
    pub pkg_config_version: Option<String>,
    /// Path of a runtime library found via `ldconfig -p`.
    pub library: Option<String>,
    pub feature_enabled: bool,
}

impl Detection {
    pub fn available(&self) -> bool {
        self.feature_enabled && self.library.is_some()
    }
}

fn pkg_config(args: &[&str]) -> Option<String> {
    Command::new("pkg-config")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Library paths to try, most specific first: the pkg-config libdir (covers a
/// user prefix via `PKG_CONFIG_PATH`), then plain sonames for the dynamic
/// loader (`ldconfig` cache, `LD_LIBRARY_PATH`).
pub fn library_candidates() -> Vec<String> {
    let mut v: Vec<String> = pkg_config(&["--variable=libdir", "projectM-4"])
        .map(|dir| {
            LIBRARY_NAMES
                .iter()
                .map(|n| format!("{dir}/{n}"))
                .filter(|p| Path::new(p).exists())
                .collect()
        })
        .unwrap_or_default();
    v.extend(LIBRARY_NAMES.iter().map(|n| n.to_string()));
    v
}

/// Probe for libprojectM without loading it.
pub fn detect() -> Detection {
    let pkg_config_version = pkg_config(&["--modversion", "projectM-4"]);
    let in_prefix = library_candidates()
        .into_iter()
        .find(|p| p.starts_with('/'));
    let library = in_prefix.or_else(|| {
        Command::new("ldconfig")
            .arg("-p")
            .output()
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .find(|l| LIBRARY_NAMES.iter().any(|n| l.trim_start().starts_with(n)))
                    .and_then(|l| l.split("=>").nth(1))
                    .map(|p| p.trim().to_string())
            })
    });
    Detection {
        pkg_config_version,
        library,
        feature_enabled: cfg!(feature = "projectm"),
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PresetError {
    #[error("preset path is outside the allowlisted directories")]
    NotAllowed,
    #[error("preset must be a .milk file")]
    Extension,
    #[error("preset larger than {MAX_PRESET_BYTES} bytes")]
    TooLarge,
    #[error("preset unreadable: {0}")]
    Io(String),
}

/// Presets are only loaded from allowlisted directories (no downloads, no
/// arbitrary paths), must be `.milk` and bounded in size.
pub fn validate_preset(path: &Path, allowlist: &[PathBuf]) -> Result<PathBuf, PresetError> {
    let canon = path
        .canonicalize()
        .map_err(|e| PresetError::Io(e.to_string()))?;
    if !allowlist
        .iter()
        .filter_map(|d| d.canonicalize().ok())
        .any(|d| canon.starts_with(&d))
    {
        return Err(PresetError::NotAllowed);
    }
    if canon
        .extension()
        .and_then(|e| e.to_str())
        .is_none_or(|e| !e.eq_ignore_ascii_case("milk"))
    {
        return Err(PresetError::Extension);
    }
    let len = std::fs::metadata(&canon)
        .map_err(|e| PresetError::Io(e.to_string()))?
        .len();
    if len > MAX_PRESET_BYTES {
        return Err(PresetError::TooLarge);
    }
    Ok(canon)
}

#[cfg(feature = "projectm")]
pub mod ffi {
    //! Runtime-loaded projectM 4 C API.
    //!
    //! Thread/context ownership: a `ProjectM` must be created, used and dropped
    //! on the thread that owns the current OpenGL context. It is deliberately
    //! neither `Send` nor `Sync` (raw pointer field).

    use libloading::{Library, Symbol};
    use std::ffi::{CString, c_char, c_float, c_int, c_uint, c_void};
    use std::path::Path;
    use thiserror::Error;

    type Handle = *mut c_void;

    #[derive(Debug, Error)]
    pub enum ProjectMError {
        #[error("libprojectM not found: {0}")]
        Library(String),
        #[error("missing symbol {0}")]
        Symbol(&'static str),
        #[error("projectm_create failed (is an OpenGL context current?)")]
        Create,
        #[error("invalid argument: {0}")]
        Argument(&'static str),
    }

    struct Api {
        create: unsafe extern "C" fn() -> Handle,
        destroy: unsafe extern "C" fn(Handle),
        load_preset_file: unsafe extern "C" fn(Handle, *const c_char, bool),
        load_preset_data: unsafe extern "C" fn(Handle, *const c_char, bool),
        set_fps: unsafe extern "C" fn(Handle, i32),
        set_window_size: unsafe extern "C" fn(Handle, usize, usize),
        pcm_add_float: unsafe extern "C" fn(Handle, *const c_float, c_uint, c_int),
        pcm_get_max_samples: unsafe extern "C" fn() -> c_uint,
        render_frame: unsafe extern "C" fn(Handle),
    }

    pub struct ProjectM {
        handle: Handle,
        api: Api,
        max_samples: usize,
        // Keep the library loaded while function pointers are alive (dropped last).
        _lib: Library,
    }

    fn load_api(lib: &Library) -> Result<Api, ProjectMError> {
        macro_rules! sym {
            ($name:literal) => {{
                // SAFETY: the symbol type matches the projectM 4 C declaration
                // listed in the module docs; the Library outlives the pointer.
                let s: Symbol<_> = unsafe { lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|_| ProjectMError::Symbol($name))?;
                *s
            }};
        }
        Ok(Api {
            create: sym!("projectm_create"),
            destroy: sym!("projectm_destroy"),
            load_preset_file: sym!("projectm_load_preset_file"),
            load_preset_data: sym!("projectm_load_preset_data"),
            set_fps: sym!("projectm_set_fps"),
            set_window_size: sym!("projectm_set_window_size"),
            pcm_add_float: sym!("projectm_pcm_add_float"),
            pcm_get_max_samples: sym!("projectm_pcm_get_max_samples"),
            render_frame: sym!("projectm_opengl_render_frame"),
        })
    }

    impl ProjectM {
        /// Load the library and create an instance. Requires a current GL context.
        pub fn new(width: usize, height: usize) -> Result<Self, ProjectMError> {
            let mut last = String::new();
            for name in super::library_candidates() {
                // SAFETY: loading a shared library runs its initializers; we only
                // load the well-known projectM soname.
                match unsafe { Library::new(&name) } {
                    Ok(lib) => {
                        let api = load_api(&lib)?;
                        // SAFETY: function pointer from the loaded library; no arguments.
                        let handle = unsafe { (api.create)() };
                        if handle.is_null() {
                            return Err(ProjectMError::Create);
                        }
                        // SAFETY: static query, no instance needed.
                        let max_samples = unsafe { (api.pcm_get_max_samples)() } as usize;
                        let mut pm = Self {
                            handle,
                            api,
                            max_samples,
                            _lib: lib,
                        };
                        pm.resize(width, height)?;
                        return Ok(pm);
                    }
                    Err(e) => last = e.to_string(),
                }
            }
            Err(ProjectMError::Library(last))
        }

        pub fn resize(&mut self, width: usize, height: usize) -> Result<(), ProjectMError> {
            if width == 0 || height == 0 || width > 8192 || height > 8192 {
                return Err(ProjectMError::Argument("size"));
            }
            // SAFETY: valid handle owned by self.
            unsafe { (self.api.set_window_size)(self.handle, width, height) };
            Ok(())
        }

        pub fn load_preset(&mut self, validated: &Path, smooth: bool) -> Result<(), ProjectMError> {
            let c = CString::new(validated.as_os_str().as_encoded_bytes())
                .map_err(|_| ProjectMError::Argument("path"))?;
            // SAFETY: valid handle; NUL-terminated path that outlives the call.
            unsafe { (self.api.load_preset_file)(self.handle, c.as_ptr(), smooth) };
            Ok(())
        }

        /// In-memory preset text (bundled original presets).
        pub fn load_preset_data(&mut self, data: &str, smooth: bool) -> Result<(), ProjectMError> {
            let c = CString::new(data).map_err(|_| ProjectMError::Argument("preset data"))?;
            // SAFETY: valid handle; NUL-terminated text that outlives the call.
            unsafe { (self.api.load_preset_data)(self.handle, c.as_ptr(), smooth) };
            Ok(())
        }

        /// Informational frame rate passed on to presets.
        pub fn set_fps(&mut self, fps: u32) {
            // SAFETY: valid handle owned by self.
            unsafe { (self.api.set_fps)(self.handle, fps.min(240) as i32) };
        }

        /// Mono f32 samples; only the newest `max_samples` are passed on.
        pub fn add_pcm_mono(&mut self, samples: &[f32]) {
            let tail = &samples[samples.len().saturating_sub(self.max_samples)..];
            if tail.is_empty() {
                return;
            }
            // SAFETY: pointer/len valid for `tail.len()` samples; 1 = PROJECTM_MONO.
            unsafe {
                (self.api.pcm_add_float)(self.handle, tail.as_ptr(), tail.len() as c_uint, 1)
            };
        }

        /// Render into the currently bound framebuffer.
        pub fn render(&mut self) {
            // SAFETY: valid handle; caller guarantees the owning GL context is current.
            unsafe { (self.api.render_frame)(self.handle) };
        }
    }

    impl Drop for ProjectM {
        fn drop(&mut self) {
            // SAFETY: handle created by projectm_create and destroyed exactly once.
            unsafe { (self.api.destroy)(self.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_never_panics() {
        let d = detect();
        assert_eq!(d.feature_enabled, cfg!(feature = "projectm"));
        if !d.feature_enabled {
            assert!(!d.available());
        }
    }

    #[test]
    fn preset_allowlist() {
        let allowed = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let good = allowed.path().join("calm.milk");
        std::fs::write(&good, "[preset00]\n").unwrap();
        let outside = other.path().join("x.milk");
        std::fs::write(&outside, "x").unwrap();
        let wrong_ext = allowed.path().join("x.so");
        std::fs::write(&wrong_ext, "x").unwrap();
        let big = allowed.path().join("big.milk");
        std::fs::write(&big, vec![b'a'; MAX_PRESET_BYTES as usize + 1]).unwrap();
        let list = vec![allowed.path().to_path_buf()];
        assert!(validate_preset(&good, &list).is_ok());
        assert_eq!(
            validate_preset(&outside, &list),
            Err(PresetError::NotAllowed)
        );
        assert_eq!(
            validate_preset(&wrong_ext, &list),
            Err(PresetError::Extension)
        );
        assert_eq!(validate_preset(&big, &list), Err(PresetError::TooLarge));
        // Traversal out of the allowlist is resolved before checking.
        let sneaky = allowed
            .path()
            .join("..")
            .join(other.path().file_name().unwrap())
            .join("x.milk");
        assert_eq!(
            validate_preset(&sneaky, &list),
            Err(PresetError::NotAllowed)
        );
    }

    #[cfg(feature = "projectm")]
    #[test]
    fn missing_library_is_a_clean_error() {
        if detect().library.is_none() {
            assert!(matches!(
                ffi::ProjectM::new(640, 360),
                Err(ffi::ProjectMError::Library(_))
            ));
        }
    }
}
