//! What the X11 frontend (x11gl.rs) and the OpenGL ES colour conversion (glrgb.rs) share: libEGL
//! loaded at run time, the EGL and DRM constants, dmabuf import into EGL images and textures, and
//! shader programs.

use std::ffi::{c_char, c_void, CStr, CString};

use anyhow::{anyhow, bail, Context as _, Result};
use glow::HasContext;

pub(crate) type EGLDisplay = *mut c_void;
pub(crate) type EGLConfig = *mut c_void;
pub(crate) type EGLContext = *mut c_void;
pub(crate) type EGLSurface = *mut c_void;
pub(crate) type EGLImage = *mut c_void;
pub(crate) type EGLint = i32;
pub(crate) type EGLBoolean = u32;
pub(crate) type EGLenum = u32;

pub(crate) const EGL_NONE: EGLint = 0x3038;
pub(crate) const EGL_ALPHA_SIZE: EGLint = 0x3021;
pub(crate) const EGL_BLUE_SIZE: EGLint = 0x3022;
pub(crate) const EGL_GREEN_SIZE: EGLint = 0x3023;
pub(crate) const EGL_RED_SIZE: EGLint = 0x3024;
pub(crate) const EGL_NATIVE_VISUAL_ID: EGLint = 0x302E;
pub(crate) const EGL_SURFACE_TYPE: EGLint = 0x3033;
pub(crate) const EGL_WINDOW_BIT: EGLint = 0x0004;
pub(crate) const EGL_RENDERABLE_TYPE: EGLint = 0x3040;
pub(crate) const EGL_OPENGL_ES2_BIT: EGLint = 0x0004;
pub(crate) const EGL_OPENGL_ES_API: EGLenum = 0x30A0;
pub(crate) const EGL_CONTEXT_CLIENT_VERSION: EGLint = 0x3098;
pub(crate) const EGL_EXTENSIONS: EGLint = 0x3055;
pub(crate) const EGL_VENDOR: EGLint = 0x3053;
pub(crate) const EGL_PLATFORM_X11_KHR: EGLenum = 0x31D5;
pub(crate) const EGL_WIDTH: EGLint = 0x3057;
pub(crate) const EGL_HEIGHT: EGLint = 0x3056;
pub(crate) const EGL_LINUX_DMA_BUF_EXT: EGLenum = 0x3270;
pub(crate) const EGL_LINUX_DRM_FOURCC_EXT: EGLint = 0x3271;
pub(crate) const EGL_DMA_BUF_PLANE0_FD_EXT: EGLint = 0x3272;
pub(crate) const EGL_DMA_BUF_PLANE0_OFFSET_EXT: EGLint = 0x3273;
pub(crate) const EGL_DMA_BUF_PLANE0_PITCH_EXT: EGLint = 0x3274;
pub(crate) const EGL_DMA_BUF_PLANE1_FD_EXT: EGLint = 0x3275;
pub(crate) const EGL_DMA_BUF_PLANE1_OFFSET_EXT: EGLint = 0x3276;
pub(crate) const EGL_DMA_BUF_PLANE1_PITCH_EXT: EGLint = 0x3277;
pub(crate) const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: EGLint = 0x3443;
pub(crate) const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: EGLint = 0x3444;
pub(crate) const EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT: EGLint = 0x3445;
pub(crate) const EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT: EGLint = 0x3446;
pub(crate) const EGL_YUV_COLOR_SPACE_HINT_EXT: EGLint = 0x327B;
pub(crate) const EGL_SAMPLE_RANGE_HINT_EXT: EGLint = 0x327C;
pub(crate) const EGL_ITU_REC709_EXT: EGLint = 0x327F;
pub(crate) const EGL_YUV_FULL_RANGE_EXT: EGLint = 0x3282;
pub(crate) const EGL_YUV_NARROW_RANGE_EXT: EGLint = 0x3283;
pub(crate) const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
pub(crate) const GL_TEXTURE_EXTERNAL_OES: u32 = 0x8D65;

pub(crate) const fn fourcc(c: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*c)
}
pub(crate) const DRM_FORMAT_R8: u32 = fourcc(b"R8  ");
pub(crate) const DRM_FORMAT_GR88: u32 = fourcc(b"GR88");
pub(crate) const DRM_FORMAT_R16: u32 = fourcc(b"R16 ");
pub(crate) const DRM_FORMAT_GR1616: u32 = fourcc(b"GR32");

pub(crate) type EGLDevice = *mut c_void;
pub(crate) const EGL_PLATFORM_DEVICE_EXT: EGLenum = 0x313F;
pub(crate) const EGL_PLATFORM_SURFACELESS_MESA: EGLenum = 0x31DD;
pub(crate) const EGL_DRM_RENDER_NODE_FILE_EXT: EGLint = 0x3377;
pub(crate) const EGL_GL_TEXTURE_2D_KHR: EGLenum = 0x30B1;
pub(crate) const EGL_GL_TEXTURE_LEVEL_KHR: EGLint = 0x30BC;
pub(crate) const DRM_FORMAT_ABGR8888: u32 = fourcc(b"AB24");
/// RGBA in memory (a CPU picture for the X11 frontend, or a converted one).
pub(crate) const DRM_FORMAT_XBGR8888: u32 = fourcc(b"XB24");
pub(crate) const DRM_FORMAT_ARGB8888: u32 = fourcc(b"AR24");
pub(crate) const DRM_FORMAT_XRGB8888: u32 = fourcc(b"XR24");

/// The EGL calls used, from libEGL.so.1.
pub(crate) struct Egl {
    _lib: libloading::Library,
    pub(crate) get_proc_address: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    pub(crate) get_display: unsafe extern "C" fn(*mut c_void) -> EGLDisplay,
    pub(crate) initialize: unsafe extern "C" fn(EGLDisplay, *mut EGLint, *mut EGLint) -> EGLBoolean,
    pub(crate) terminate: unsafe extern "C" fn(EGLDisplay) -> EGLBoolean,
    pub(crate) query_string: unsafe extern "C" fn(EGLDisplay, EGLint) -> *const c_char,
    pub(crate) bind_api: unsafe extern "C" fn(EGLenum) -> EGLBoolean,
    pub(crate) choose_config: unsafe extern "C" fn(EGLDisplay, *const EGLint, *mut EGLConfig, EGLint, *mut EGLint) -> EGLBoolean,
    pub(crate) get_config_attrib: unsafe extern "C" fn(EGLDisplay, EGLConfig, EGLint, *mut EGLint) -> EGLBoolean,
    pub(crate) create_context: unsafe extern "C" fn(EGLDisplay, EGLConfig, EGLContext, *const EGLint) -> EGLContext,
    pub(crate) destroy_context: unsafe extern "C" fn(EGLDisplay, EGLContext) -> EGLBoolean,
    pub(crate) create_window_surface: unsafe extern "C" fn(EGLDisplay, EGLConfig, std::os::raw::c_ulong, *const EGLint) -> EGLSurface,
    pub(crate) destroy_surface: unsafe extern "C" fn(EGLDisplay, EGLSurface) -> EGLBoolean,
    pub(crate) make_current: unsafe extern "C" fn(EGLDisplay, EGLSurface, EGLSurface, EGLContext) -> EGLBoolean,
    pub(crate) swap_buffers: unsafe extern "C" fn(EGLDisplay, EGLSurface) -> EGLBoolean,
    pub(crate) swap_interval: unsafe extern "C" fn(EGLDisplay, EGLint) -> EGLBoolean,
    pub(crate) get_error: unsafe extern "C" fn() -> EGLint,
}

/// libEGL for the OpenGL ES colour conversion (glrgb.rs), loaded once and never unloaded: its
/// displays are never terminated (one per process, shared by every window's decoder), and
/// unloading the library under an initialised display can crash at the next load or at exit.
pub(crate) fn shared() -> Result<&'static Egl> {
    static EGL: std::sync::OnceLock<std::result::Result<Egl, String>> = std::sync::OnceLock::new();
    EGL.get_or_init(|| Egl::load().map_err(|e| format!("{e:#}"))).as_ref().map_err(|e| anyhow!("{e}"))
}

impl Egl {
    pub(crate) fn load() -> Result<Egl> {
        // SAFETY: loading the system's EGL library and looking up its standard entry points,
        // with the signatures of the EGL 1.4 specification.
        unsafe {
            let lib = libloading::Library::new("libEGL.so.1").context("libEGL.so.1 (Mesa's EGL) isn't installed")?;
            macro_rules! f {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).with_context(|| format!("libEGL has no {}", $name))?
                };
            }
            Ok(Egl {
                get_proc_address: f!("eglGetProcAddress"),
                get_display: f!("eglGetDisplay"),
                initialize: f!("eglInitialize"),
                terminate: f!("eglTerminate"),
                query_string: f!("eglQueryString"),
                bind_api: f!("eglBindAPI"),
                choose_config: f!("eglChooseConfig"),
                get_config_attrib: f!("eglGetConfigAttrib"),
                create_context: f!("eglCreateContext"),
                destroy_context: f!("eglDestroyContext"),
                create_window_surface: f!("eglCreateWindowSurface"),
                destroy_surface: f!("eglDestroySurface"),
                make_current: f!("eglMakeCurrent"),
                swap_buffers: f!("eglSwapBuffers"),
                swap_interval: f!("eglSwapInterval"),
                get_error: f!("eglGetError"),
                _lib: lib,
            })
        }
    }

    pub(crate) fn proc(&self, name: &str) -> *mut c_void {
        let c = CString::new(name).unwrap();
        // SAFETY: a NUL-terminated name.
        unsafe { (self.get_proc_address)(c.as_ptr()) }
    }

    pub(crate) fn need(&self, name: &str) -> Result<*mut c_void> {
        let p = self.proc(name);
        if p.is_null() { Err(anyhow!("EGL/GL has no {name}")) } else { Ok(p) }
    }

    pub(crate) fn error(&self) -> EGLint {
        // SAFETY: plain EGL call.
        unsafe { (self.get_error)() }
    }
}

pub(crate) fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: EGL returns NUL-terminated strings.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

pub(crate) fn fourcc_name(f: u32) -> String {
    String::from_utf8_lossy(&f.to_le_bytes()).trim_end().to_string()
}

pub(crate) type CreateImage = unsafe extern "C" fn(EGLDisplay, EGLContext, EGLenum, *mut c_void, *const EGLint) -> EGLImage;
pub(crate) type DestroyImage = unsafe extern "C" fn(EGLDisplay, EGLImage) -> EGLBoolean;
type ImageTarget = unsafe extern "C" fn(u32, EGLImage);

/// Importing dmabufs (EGL_EXT_image_dma_buf_import) and binding EGL images to textures.
pub(crate) struct Images {
    pub(crate) create_image: CreateImage,
    pub(crate) destroy_image: DestroyImage,
    image_target: ImageTarget,
    /// EGL_EXT_image_dma_buf_import_modifiers: planes' modifiers can be given.
    modifiers: bool,
}

impl Images {
    pub(crate) fn load(egl: &Egl, modifiers: bool) -> Result<Images> {
        // SAFETY: the extension entry points with their specified signatures.
        unsafe {
            Ok(Images {
                create_image: std::mem::transmute::<*mut c_void, CreateImage>(egl.need("eglCreateImageKHR")?),
                destroy_image: std::mem::transmute::<*mut c_void, DestroyImage>(egl.need("eglDestroyImageKHR")?),
                image_target: std::mem::transmute::<*mut c_void, ImageTarget>(egl.need("glEGLImageTargetTexture2DOES")?),
                modifiers,
            })
        }
    }

    /// One dmabuf image: `planes` (fd, offset, pitch, modifier), one or two. `hints`: the
    /// BT.709 matrix and this range (full or not), for YUV the driver converts itself.
    pub(crate) fn dmabuf(&self, egl: &Egl, display: EGLDisplay, (w, h): (u32, u32), format: u32, planes: &[(i32, u32, u32, u64)], hints: Option<bool>) -> Option<EGLImage> {
        let mut a = vec![EGL_WIDTH, w as i32, EGL_HEIGHT, h as i32, EGL_LINUX_DRM_FOURCC_EXT, format as i32];
        let keys = [
            (EGL_DMA_BUF_PLANE0_FD_EXT, EGL_DMA_BUF_PLANE0_OFFSET_EXT, EGL_DMA_BUF_PLANE0_PITCH_EXT, EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT),
            (EGL_DMA_BUF_PLANE1_FD_EXT, EGL_DMA_BUF_PLANE1_OFFSET_EXT, EGL_DMA_BUF_PLANE1_PITCH_EXT, EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT, EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT),
        ];
        for (&(fd, offset, pitch, modifier), k) in planes.iter().zip(keys) {
            a.extend([k.0, fd, k.1, offset as i32, k.2, pitch as i32]);
            if self.modifiers && modifier != DRM_FORMAT_MOD_INVALID {
                a.extend([k.3, modifier as u32 as i32, k.4, (modifier >> 32) as u32 as i32]);
            }
        }
        if let Some(full) = hints {
            a.extend([EGL_YUV_COLOR_SPACE_HINT_EXT, EGL_ITU_REC709_EXT, EGL_SAMPLE_RANGE_HINT_EXT, if full { EGL_YUV_FULL_RANGE_EXT } else { EGL_YUV_NARROW_RANGE_EXT }]);
        }
        a.push(EGL_NONE);
        // SAFETY: a NONE-terminated attribute list; EGL dups the fds it needs.
        let img = unsafe { (self.create_image)(display, std::ptr::null_mut(), EGL_LINUX_DMA_BUF_EXT, std::ptr::null_mut(), a.as_ptr()) };
        if img.is_null() {
            log::debug!("dmabuf import of {} failed ({:#x})", fourcc_name(format), egl.error());
            None
        } else {
            Some(img)
        }
    }

    /// A texture holding `img`, which goes either way (a texture keeps what it was bound to).
    pub(crate) fn texture(&self, gl: &glow::Context, display: EGLDisplay, target: u32, img: EGLImage) -> Result<glow::NativeTexture> {
        // SAFETY: GL calls on the current context; the image is ours.
        unsafe {
            let tex = match gl.create_texture() {
                Ok(t) => t,
                Err(e) => {
                    (self.destroy_image)(display, img);
                    bail!("{e}");
                }
            };
            gl.bind_texture(target, Some(tex));
            for (p, v) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(target, p, v as i32);
            }
            (self.image_target)(target, img);
            (self.destroy_image)(display, img);
            Ok(tex)
        }
    }
}

pub(crate) struct Prog {
    pub(crate) prog: glow::NativeProgram,
    pub(crate) dst: Option<glow::NativeUniformLocation>,
    pub(crate) src: Option<glow::NativeUniformLocation>,
    pub(crate) extra: Vec<Option<glow::NativeUniformLocation>>,
}

/// A program of the shared vertex shader (VERTEX) and `fragment`, with `uniforms` looked up
/// into `extra` in order.
pub(crate) fn program(gl: &glow::Context, fragment: &str, extension: &str, uniforms: &[&str]) -> Result<Prog> {
    // SAFETY: GL calls on the current context.
    unsafe {
        let prog = gl.create_program().map_err(|e| anyhow!("{e}"))?;
        for (kind, src) in [(glow::VERTEX_SHADER, VERTEX.to_string()), (glow::FRAGMENT_SHADER, format!("{extension}{PRECISION}{fragment}"))] {
            let sh = gl.create_shader(kind).map_err(|e| anyhow!("{e}"))?;
            gl.shader_source(sh, &src);
            gl.compile_shader(sh);
            if !gl.get_shader_compile_status(sh) {
                bail!("shader: {}", gl.get_shader_info_log(sh));
            }
            gl.attach_shader(prog, sh);
            gl.delete_shader(sh);
        }
        gl.bind_attrib_location(prog, 0, "a_pos");
        gl.link_program(prog);
        if !gl.get_program_link_status(prog) {
            bail!("shader program: {}", gl.get_program_info_log(prog));
        }
        Ok(Prog {
            dst: gl.get_uniform_location(prog, "u_dst"),
            src: gl.get_uniform_location(prog, "u_src"),
            extra: uniforms.iter().map(|u| gl.get_uniform_location(prog, u)).collect(),
            prog,
        })
    }
}

/// The vertex shader every program shares: a rectangle `u_dst` (clip space) showing `u_src` of
/// the picture (0..1).
pub(crate) const VERTEX: &str = "
attribute vec2 a_pos;
uniform vec4 u_dst;
uniform vec4 u_src;
varying vec2 v_uv;
void main() {
    gl_Position = vec4(mix(u_dst.xy, u_dst.zw, a_pos), 0.0, 1.0);
    v_uv = mix(u_src.xy, u_src.zw, a_pos);
}";

pub(crate) const PRECISION: &str = "
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
";

pub(crate) const YUV: &str = "
uniform sampler2D u_y;
uniform sampler2D u_uv;
uniform mat4 u_m;
varying vec2 v_uv;
void main() {
    vec4 yuv = vec4(texture2D(u_y, v_uv).r, texture2D(u_uv, v_uv).rg, 1.0);
    gl_FragColor = vec4(clamp((u_m * yuv).rgb, 0.0, 1.0), 1.0);
}";

pub(crate) const EXTERNAL: &str = "
uniform samplerExternalOES u_t;
varying vec2 v_uv;
void main() {
    gl_FragColor = vec4(texture2D(u_t, v_uv).rgb, 1.0);
}";

/// BT.709 Y'CbCr → R'G'B' for the plane shader: a column-major 4×4 matrix taking
/// (Y, Cb, Cr, 1) as the textures give them (normalised: 8-bit samples /255; P010's 16-bit
/// samples /65535, its 10 bits at the top) to R'G'B' in 0..1. `full`: full range (0..2^bits-1)
/// rather than limited (16..235 and 16..240, scaled for 10-bit).
pub fn yuv_to_rgb(bits: u32, full: bool) -> [f32; 16] {
    let (kr, kb) = (0.2126f64, 0.0722f64);
    let kg = 1.0 - kr - kb;
    // Normalised sample → code value.
    let scale = if bits == 8 { 255.0 } else { 65535.0 / (1u32 << (16 - bits)) as f64 };
    let k = (1u32 << (bits - 8)) as f64;
    let max = ((1u32 << bits) - 1) as f64;
    // Y = ay·n + by; C = ac·n + bc.
    let (ay, by, ac, bc) = if full {
        (scale / max, 0.0, scale / max, -((1u32 << (bits - 1)) as f64) / max)
    } else {
        (scale / (219.0 * k), -16.0 / 219.0, scale / (224.0 * k), -128.0 / 224.0)
    };
    let cr_r = 2.0 * (1.0 - kr);
    let cb_g = -2.0 * kb * (1.0 - kb) / kg;
    let cr_g = -2.0 * kr * (1.0 - kr) / kg;
    let cb_b = 2.0 * (1.0 - kb);
    let m = [
        // Column 0: Y.
        ay, ay, ay, 0.0,
        // Column 1: Cb.
        0.0, cb_g * ac, cb_b * ac, 0.0,
        // Column 2: Cr.
        cr_r * ac, cr_g * ac, 0.0, 0.0,
        // Column 3: offsets.
        by + cr_r * bc, by + (cb_g + cr_g) * bc, by + cb_b * bc, 1.0,
    ];
    m.map(|v| v as f32)
}

/// What the plane shader makes of one pixel (for the tests).
#[cfg(test)]
pub fn convert(m: &[f32; 16], y: f32, cb: f32, cr: f32) -> [f32; 3] {
    let v = [y, cb, cr, 1.0];
    std::array::from_fn(|row| (0..4).map(|col| m[col * 4 + row] * v[col]).sum::<f32>().clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
    }

    #[test]
    fn limited_range_8_bit() {
        let m = yuv_to_rgb(8, false);
        let n = |c: f32| c / 255.0;
        assert!(close(convert(&m, n(16.0), n(128.0), n(128.0)), [0.0; 3]), "black");
        assert!(close(convert(&m, n(235.0), n(128.0), n(128.0)), [1.0; 3]), "white");
        // BT.709 red, green and blue.
        assert!(close(convert(&m, n(63.0), n(102.0), n(240.0)), [1.0, 0.0, 0.0]));
        assert!(close(convert(&m, n(173.0), n(42.0), n(26.0)), [0.0, 1.0, 0.0]));
        assert!(close(convert(&m, n(32.0), n(240.0), n(118.0)), [0.0, 0.0, 1.0]));
    }

    #[test]
    fn full_range_8_bit() {
        let m = yuv_to_rgb(8, true);
        let n = |c: f32| c / 255.0;
        assert!(close(convert(&m, 0.0, n(128.0), n(128.0)), [0.0; 3]));
        assert!(close(convert(&m, 1.0, n(128.0), n(128.0)), [1.0; 3]));
        let grey = convert(&m, n(128.0), n(128.0), n(128.0));
        assert!(close(grey, [128.0 / 255.0; 3]), "{grey:?}");
    }

    #[test]
    fn p010_samples() {
        // 10-bit code values sit in the top bits of 16-bit samples.
        let m = yuv_to_rgb(10, false);
        let n = |c10: f32| c10 * 64.0 / 65535.0;
        assert!(close(convert(&m, n(64.0), n(512.0), n(512.0)), [0.0; 3]), "black");
        assert!(close(convert(&m, n(940.0), n(512.0), n(512.0)), [1.0; 3]), "white");
        assert!(close(convert(&m, n(250.0), n(409.0), n(960.0)), [1.0, 0.0, 0.0]), "{:?}", convert(&m, n(250.0), n(409.0), n(960.0)));
        let m = yuv_to_rgb(10, true);
        assert!(close(convert(&m, n(1023.0), n(512.0), n(512.0)), [1.0; 3]));
    }
}
