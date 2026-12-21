//! projectM on a dedicated thread with a headless EGL (OpenGL 3.3 core)
//! context. Each frame is rendered into an off-screen pbuffer, read back with
//! `glReadPixels` and published through a single-slot [`Feed`] mailbox, which
//! the Bevy renderer uploads as a texture. That CPU readback is the bounded
//! GL→wgpu bridge: no GL/Vulkan interop, one frame of memory, and the internal
//! size is capped by config.
//!
//! The GL context, the projectM instance and every GL call stay on this
//! thread. The thread ends when every `Feed` is dropped.

use crate::ffi::ProjectM;
use crate::{Feed, FeedSource, VisualFrame, feed};
use libloading::Library;
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VisualizerError {
    #[error("EGL: {0}")]
    Egl(String),
    #[error(transparent)]
    ProjectM(#[from] crate::ffi::ProjectMError),
    #[error("visualizer thread: {0}")]
    Thread(String),
}

pub enum PresetSource {
    /// Validated path inside an allowlisted directory.
    File(PathBuf),
    /// Bundled preset text.
    Data(&'static str),
}

pub struct VisualizerConfig {
    /// Initial internal render size (the renderer may request another).
    pub width: u32,
    pub height: u32,
    /// Upper bound for any requested size (bounds readback cost).
    pub max_width: u32,
    pub max_height: u32,
    pub fps: u32,
    pub presets: Vec<PresetSource>,
    pub preset_duration: Duration,
}

/// Start the visualizer. Returns once the GL context and projectM instance
/// exist, so a failure here lets the caller fall back to lyrics mode.
pub fn spawn(cfg: VisualizerConfig) -> Result<Feed, VisualizerError> {
    let (feed, source) = feed();
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("projectm".into())
        .spawn(move || {
            let mut vis = match Visualizer::new(&cfg) {
                Ok(v) => {
                    let _ = ready_tx.send(Ok(()));
                    v
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            vis.run(&cfg, &source);
        })
        .map_err(|e| VisualizerError::Thread(e.to_string()))?;
    ready_rx
        .recv()
        .map_err(|e| VisualizerError::Thread(e.to_string()))??;
    Ok(feed)
}

struct Visualizer {
    // Field order = drop order: projectM needs the context while it is destroyed.
    pm: ProjectM,
    gl: Egl,
    width: u32,
    height: u32,
    preset: usize,
}

impl Visualizer {
    fn new(cfg: &VisualizerConfig) -> Result<Self, VisualizerError> {
        let (width, height) = clamp_size(cfg.width, cfg.height, cfg);
        let gl = Egl::new(width, height)?;
        let mut pm = ProjectM::new(width as usize, height as usize)?;
        pm.set_fps(cfg.fps);
        let mut v = Self {
            pm,
            gl,
            width,
            height,
            preset: 0,
        };
        v.load_preset(cfg, false);
        Ok(v)
    }

    fn load_preset(&mut self, cfg: &VisualizerConfig, smooth: bool) {
        let Some(p) = cfg.presets.get(self.preset % cfg.presets.len().max(1)) else {
            return;
        };
        let r = match p {
            PresetSource::File(path) => self.pm.load_preset(path, smooth),
            PresetSource::Data(text) => self.pm.load_preset_data(text, smooth),
        };
        if let Err(e) = r {
            tracing::warn!("preset {} failed: {e}", self.preset);
        }
    }

    fn run(&mut self, cfg: &VisualizerConfig, source: &FeedSource) {
        let frame_time = Duration::from_secs_f64(1.0 / f64::from(cfg.fps.clamp(1, 120)));
        let mut next = Instant::now();
        let mut preset_since = Instant::now();
        loop {
            let Some(pcm) = source.drain_pcm() else {
                return; // every Feed dropped: renderer is gone
            };
            self.pm.add_pcm_mono(&pcm);
            if let Some((w, h)) = source.take_size_request() {
                let (w, h) = clamp_size(w, h, cfg);
                if (w, h) != (self.width, self.height) {
                    match self.gl.resize(w, h) {
                        Ok(()) => {
                            self.width = w;
                            self.height = h;
                            let _ = self.pm.resize(w as usize, h as usize);
                        }
                        Err(e) => tracing::warn!("visualizer resize failed: {e}"),
                    }
                }
            }
            if cfg.presets.len() > 1 && preset_since.elapsed() >= cfg.preset_duration {
                self.preset += 1;
                self.load_preset(cfg, true);
                preset_since = Instant::now();
            }
            self.pm.render();
            source.publish(VisualFrame {
                width: self.width,
                height: self.height,
                rgba: self.gl.read_pixels(self.width, self.height),
            });
            next += frame_time;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else {
                next = now; // fell behind: do not try to catch up
            }
        }
    }
}

fn clamp_size(w: u32, h: u32, cfg: &VisualizerConfig) -> (u32, u32) {
    let s = (f64::from(cfg.max_width) / f64::from(w.max(1)))
        .min(f64::from(cfg.max_height) / f64::from(h.max(1)))
        .min(1.0);
    // Even sizes, at least 64 px: projectM's mesh and blur passes expect sane sizes.
    let fit = |v: u32| (((f64::from(v) * s) as u32).max(64) / 2) * 2;
    (fit(w), fit(h))
}

// ----------------------------------------------------------------------------- EGL

type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglSurface = *mut c_void;
type EglContext = *mut c_void;

const EGL_NONE: i32 = 0x3038;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_PBUFFER_BIT: i32 = 0x0001;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_BIT: i32 = 0x0008;
const EGL_RED_SIZE: i32 = 0x3024;
const EGL_GREEN_SIZE: i32 = 0x3023;
const EGL_BLUE_SIZE: i32 = 0x3022;
const EGL_ALPHA_SIZE: i32 = 0x3021;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_OPENGL_API: u32 = 0x30A2;
const EGL_CONTEXT_MAJOR_VERSION: i32 = 0x3098;
const EGL_CONTEXT_MINOR_VERSION: i32 = 0x30FB;
const EGL_CONTEXT_OPENGL_PROFILE_MASK: i32 = 0x30FD;
const EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT: i32 = 0x0001;
const EGL_PLATFORM_SURFACELESS_MESA: u32 = 0x31DD;

const GL_PACK_ALIGNMENT: u32 = 0x0D05;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;

struct Egl {
    display: EglDisplay,
    config: EglConfig,
    surface: EglSurface,
    context: EglContext,
    make_current: unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> u32,
    create_pbuffer: unsafe extern "C" fn(EglDisplay, EglConfig, *const i32) -> EglSurface,
    destroy_surface: unsafe extern "C" fn(EglDisplay, EglSurface) -> u32,
    destroy_context: unsafe extern "C" fn(EglDisplay, EglContext) -> u32,
    terminate: unsafe extern "C" fn(EglDisplay) -> u32,
    get_error: unsafe extern "C" fn() -> i32,
    read_pixels: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
    pixel_store: unsafe extern "C" fn(u32, i32),
    viewport: unsafe extern "C" fn(i32, i32, i32, i32),
    _lib: Library,
}

impl Egl {
    fn new(width: u32, height: u32) -> Result<Self, VisualizerError> {
        let err = |m: &str| VisualizerError::Egl(m.to_string());
        // SAFETY: loading the system EGL loader (glvnd/Mesa).
        let lib = unsafe { Library::new("libEGL.so.1") }.map_err(|e| err(&e.to_string()))?;
        macro_rules! sym {
            ($name:literal) => {{
                // SAFETY: signature matches the EGL 1.5 declaration; `lib` is
                // kept alive in the returned struct.
                *unsafe { lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|_| err(concat!("missing ", $name)))?
            }};
        }
        let get_proc: unsafe extern "C" fn(*const c_char) -> *mut c_void =
            sym!("eglGetProcAddress");
        let get_platform_display: unsafe extern "C" fn(
            u32,
            *mut c_void,
            *const isize,
        ) -> EglDisplay = sym!("eglGetPlatformDisplay");
        let initialize: unsafe extern "C" fn(EglDisplay, *mut i32, *mut i32) -> u32 =
            sym!("eglInitialize");
        let bind_api: unsafe extern "C" fn(u32) -> u32 = sym!("eglBindAPI");
        let choose_config: unsafe extern "C" fn(
            EglDisplay,
            *const i32,
            *mut EglConfig,
            i32,
            *mut i32,
        ) -> u32 = sym!("eglChooseConfig");
        let create_context: unsafe extern "C" fn(
            EglDisplay,
            EglConfig,
            EglContext,
            *const i32,
        ) -> EglContext = sym!("eglCreateContext");
        let make_current = sym!("eglMakeCurrent");
        let create_pbuffer = sym!("eglCreatePbufferSurface");
        let destroy_surface = sym!("eglDestroySurface");
        let destroy_context = sym!("eglDestroyContext");
        let terminate = sym!("eglTerminate");
        let get_error: unsafe extern "C" fn() -> i32 = sym!("eglGetError");

        // Surfaceless: no window system needed (works on Wayland, X11, headless).
        // SAFETY: EGL_DEFAULT_DISPLAY (null) native display, no attributes.
        let display = unsafe {
            get_platform_display(
                EGL_PLATFORM_SURFACELESS_MESA,
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if display.is_null() {
            return Err(err(
                "no surfaceless EGL display (Mesa EGL_MESA_platform_surfaceless)",
            ));
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: valid display, out-pointers to locals.
        if unsafe { initialize(display, &mut major, &mut minor) } == 0 {
            return Err(err("eglInitialize failed"));
        }
        // SAFETY: plain enum argument.
        if unsafe { bind_api(EGL_OPENGL_API) } == 0 {
            return Err(err("desktop OpenGL not available through EGL"));
        }
        let attribs = [
            EGL_SURFACE_TYPE,
            EGL_PBUFFER_BIT,
            EGL_RENDERABLE_TYPE,
            EGL_OPENGL_BIT,
            EGL_RED_SIZE,
            8,
            EGL_GREEN_SIZE,
            8,
            EGL_BLUE_SIZE,
            8,
            EGL_ALPHA_SIZE,
            8,
            EGL_NONE,
        ];
        let mut config: EglConfig = std::ptr::null_mut();
        let mut count = 0;
        // SAFETY: NONE-terminated attribute list; room for exactly one config.
        if unsafe { choose_config(display, attribs.as_ptr(), &mut config, 1, &mut count) } == 0
            || count < 1
        {
            return Err(err("no RGBA8 pbuffer OpenGL config"));
        }
        let ctx_attribs = [
            EGL_CONTEXT_MAJOR_VERSION,
            3,
            EGL_CONTEXT_MINOR_VERSION,
            3,
            EGL_CONTEXT_OPENGL_PROFILE_MASK,
            EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
            EGL_NONE,
        ];
        // SAFETY: valid display/config; no share context; NONE-terminated list.
        let context =
            unsafe { create_context(display, config, std::ptr::null_mut(), ctx_attribs.as_ptr()) };
        if context.is_null() {
            return Err(err("OpenGL 3.3 core context unavailable"));
        }
        let gl_fn = |name: &str| -> Result<*mut c_void, VisualizerError> {
            let c = std::ffi::CString::new(name).expect("static name");
            // SAFETY: NUL-terminated name; EGL returns null for unknown names.
            let p = unsafe { get_proc(c.as_ptr()) };
            if p.is_null() {
                Err(err(&format!("missing GL function {name}")))
            } else {
                Ok(p)
            }
        };
        // SAFETY: the pointers come from eglGetProcAddress for these exact GL
        // entry points, whose C signatures the transmuted types match.
        let (read_pixels, pixel_store, viewport) = unsafe {
            (
                std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
                >(gl_fn("glReadPixels")?),
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32, i32)>(gl_fn(
                    "glPixelStorei",
                )?),
                std::mem::transmute::<*mut c_void, unsafe extern "C" fn(i32, i32, i32, i32)>(
                    gl_fn("glViewport")?,
                ),
            )
        };
        let mut egl = Self {
            display,
            config,
            surface: std::ptr::null_mut(),
            context,
            make_current,
            create_pbuffer,
            destroy_surface,
            destroy_context,
            terminate,
            get_error,
            read_pixels,
            pixel_store,
            viewport,
            _lib: lib,
        };
        egl.resize(width, height)?;
        // SAFETY: context current on this thread.
        unsafe { (egl.pixel_store)(GL_PACK_ALIGNMENT, 1) };
        tracing::info!(egl = %format!("{major}.{minor}"), width, height, "projectM EGL context ready");
        Ok(egl)
    }

    /// (Re)create the pbuffer: projectM always renders to framebuffer 0.
    fn resize(&mut self, width: u32, height: u32) -> Result<(), VisualizerError> {
        let attribs = [EGL_WIDTH, width as i32, EGL_HEIGHT, height as i32, EGL_NONE];
        // SAFETY: valid display/config; NONE-terminated list.
        let surface = unsafe { (self.create_pbuffer)(self.display, self.config, attribs.as_ptr()) };
        if surface.is_null() {
            // SAFETY: no arguments.
            let code = unsafe { (self.get_error)() };
            return Err(VisualizerError::Egl(format!(
                "pbuffer {width}x{height}: 0x{code:x}"
            )));
        }
        // SAFETY: surface and context belong to this display; current on this thread only.
        if unsafe { (self.make_current)(self.display, surface, surface, self.context) } == 0 {
            // SAFETY: surface was created above and is not current.
            unsafe { (self.destroy_surface)(self.display, surface) };
            return Err(VisualizerError::Egl("eglMakeCurrent failed".into()));
        }
        if !self.surface.is_null() {
            // SAFETY: the old surface is no longer current.
            unsafe { (self.destroy_surface)(self.display, self.surface) };
        }
        self.surface = surface;
        // SAFETY: context is current.
        unsafe { (self.viewport)(0, 0, width as i32, height as i32) };
        Ok(())
    }

    fn read_pixels(&self, width: u32, height: u32) -> Vec<u8> {
        let mut buf = vec![0u8; width as usize * height as usize * 4];
        // SAFETY: context current; buffer holds width*height RGBA8 with pack alignment 1.
        unsafe {
            (self.read_pixels)(
                0,
                0,
                width as i32,
                height as i32,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                buf.as_mut_ptr().cast(),
            )
        };
        buf
    }
}

impl Drop for Egl {
    fn drop(&mut self) {
        // SAFETY: handles created by this struct, released once, in reverse order.
        unsafe {
            (self.make_current)(
                self.display,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            if !self.surface.is_null() {
                (self.destroy_surface)(self.display, self.surface);
            }
            (self.destroy_context)(self.display, self.context);
            (self.terminate)(self.display);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> VisualizerConfig {
        VisualizerConfig {
            width: 640,
            height: 360,
            max_width: 1280,
            max_height: 720,
            fps: 60,
            presets: vec![PresetSource::Data(crate::BUNDLED_PRESETS[0])],
            preset_duration: Duration::from_secs(30),
        }
    }

    #[test]
    fn size_is_bounded_even_and_keeps_aspect() {
        let c = cfg();
        assert_eq!(clamp_size(2560, 1080, &c), (1280, 540));
        assert_eq!(clamp_size(1001, 501, &c), (1000, 500));
        assert_eq!(clamp_size(0, 0, &c), (64, 64));
    }

    /// Real GL + libprojectM: renders frames, reads them back, publishes
    /// through the feed and stops when the feed is dropped. Skipped (passes)
    /// when libprojectM 4 is not installed.
    #[test]
    fn renders_frames_through_the_feed() {
        if crate::detect().library.is_none() {
            eprintln!("libprojectM 4 not found; skipping");
            return;
        }
        let feed = spawn(cfg()).expect("visualizer starts");
        let t0 = Instant::now();
        let mut frames = 0;
        let mut lit = false;
        while t0.elapsed() < Duration::from_secs(3) && !(frames >= 10 && lit) {
            feed.push_pcm((0..735).map(|i| (i as f32 * 0.05).sin() * 0.8).collect());
            if let Some(f) = feed.take_frame() {
                assert_eq!(f.rgba.len(), (f.width * f.height * 4) as usize);
                lit |= f.rgba.chunks(4).any(|p| p[0] > 8 || p[1] > 8 || p[2] > 8);
                frames += 1;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        assert!(frames >= 10, "got {frames} frames");
        assert!(lit, "visualizer output is not all black");
        feed.request_size(320, 180);
        std::thread::sleep(Duration::from_millis(100));
        let f = std::iter::repeat_with(|| {
            std::thread::sleep(Duration::from_millis(16));
            feed.take_frame()
        })
        .take(30)
        .flatten()
        .find(|f| f.width == 320)
        .expect("resized frame");
        assert_eq!(f.height, 180);
    }
}
