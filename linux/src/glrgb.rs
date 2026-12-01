//! YUV → RGB on the GPU with EGL and OpenGL ES, where VA-API has no video processing to do it
//! (`scale_vaapi` fails: Asahi Linux on Apple M1/M2, whose HEVC decoder sits behind
//! libva-v4l2-request and has no VPP entry point). Compositors that need RGB (Hyprland, see
//! decode::rgb_output) then still get it without the CPU: each decoded picture's planes are
//! imported (EGL_EXT_image_dma_buf_import), drawn with the X11 frontend's YUV shader into a
//! texture, and that texture goes to the compositor as a dmabuf (EGL_MESA_image_dma_buf_export).
//!
//! No window and no display server: a context on the render node itself (EGL_EXT_platform_device,
//! or Mesa's surfaceless platform where devices can't be listed). One per window's decoder, on
//! its decode thread; current only while a picture is drawn.

use std::ffi::{c_char, c_void};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use glow::HasContext;

use crate::decode::{Plane, DRM_FORMAT_NV12, DRM_FORMAT_P010};
use crate::egl::{self, *};

type ExportQuery = unsafe extern "C" fn(EGLDisplay, EGLImage, *mut EGLint, *mut EGLint, *mut u64) -> EGLBoolean;
type Export = unsafe extern "C" fn(EGLDisplay, EGLImage, *mut EGLint, *mut EGLint, *mut EGLint) -> EGLBoolean;

/// Pictures out with the compositor at once, at most: it holds a few (ui.rs's in_use), and a
/// window being resized keeps some of the old size until they come back.
const MAX_SLOTS: usize = 12;
/// Free pictures of the current size kept for reuse (the next one drawn included); more are let
/// go.
const SPARE_SLOTS: usize = 4;

/// One RGB picture's memory, as the compositor is given it: kept alive (by the GpuFrame holding
/// it) until the compositor lets the buffer go, and only then drawn into again.
pub struct Slot {
    /// Each plane's dmabuf, offset and stride (one plane, unless the driver adds a metadata one).
    planes: Vec<(OwnedFd, u32, u32)>,
    modifier: u64,
    pub format: u32,
    size: (u32, u32),
}

impl Slot {
    pub fn planes(&self) -> Vec<Plane> {
        self.planes.iter().map(|(fd, offset, stride)| Plane { fd: fd.as_raw_fd(), offset: *offset, stride: *stride, modifier: self.modifier }).collect()
    }
}

/// A slot and the GL objects drawing into it (which only this context may touch).
struct Target {
    slot: Arc<Slot>,
    tex: glow::NativeTexture,
    fbo: glow::NativeFramebuffer,
}

impl Target {
    fn free(&self) -> bool {
        Arc::strong_count(&self.slot) == 1
    }
}

/// A decoded picture's planes in GPU memory (DRM PRIME), as decode.rs maps them.
pub struct Picture<'a> {
    pub size: (u32, u32),
    pub format: u32,
    pub planes: &'a [Plane],
    pub full_range: bool,
}

pub struct GlToRgb {
    egl: &'static Egl,
    display: EGLDisplay,
    context: EGLContext,
    gl: glow::Context,
    images: Images,
    export_query: ExportQuery,
    export: Export,
    yuv: Prog,
    external: Option<Prog>,
    quad: glow::NativeBuffer,
    targets: Vec<Target>,
    /// The driver turned single planes away once: whole pictures from then on.
    split_failed: bool,
    logged: bool,
}

// The context is current only while `convert` (or set-up, or drop) runs, and released before it
// returns, so nothing here is tied to the thread between calls.
unsafe impl Send for GlToRgb {}

impl GlToRgb {
    /// A context on `render_node` (the GPU the decoder and compositor use).
    pub fn new(render_node: &str) -> Result<GlToRgb> {
        let egl = egl::shared()?;
        // SAFETY: EGL calls with valid arguments; pointers live through each call.
        unsafe {
            let client = cstr((egl.query_string)(std::ptr::null_mut(), EGL_EXTENSIONS));
            let gpd: unsafe extern "C" fn(EGLenum, *mut c_void, *const EGLint) -> EGLDisplay = std::mem::transmute(egl.need("eglGetPlatformDisplayEXT")?);
            // The compositor's GPU, not whichever comes first: its buffers must be ones the
            // compositor can show. Surfaceless only where devices can't say their render node.
            let device = if client.contains("EGL_EXT_platform_device") && client.contains("EGL_EXT_device_enumeration") {
                device_for(egl, render_node)?
            } else {
                None
            };
            let by_device = device.is_some();
            let display = if let Some(dev) = device {
                gpd(EGL_PLATFORM_DEVICE_EXT, dev, std::ptr::null())
            } else if client.contains("EGL_MESA_platform_surfaceless") {
                gpd(EGL_PLATFORM_SURFACELESS_MESA, std::ptr::null_mut(), std::ptr::null())
            } else {
                bail!("no EGL display without a window (EGL_EXT_platform_device / EGL_MESA_platform_surfaceless)");
            };
            if display.is_null() {
                bail!("no EGL display for {render_node} ({:#x})", egl.error());
            }
            // Never eglTerminate'd: a platform display is one per process, shared by every
            // window's decoder.
            let (mut major, mut minor) = (0, 0);
            if (egl.initialize)(display, &mut major, &mut minor) == 0 {
                bail!("eglInitialize failed ({:#x})", egl.error());
            }
            let ext = cstr((egl.query_string)(display, EGL_EXTENSIONS));
            for need in ["EGL_EXT_image_dma_buf_import", "EGL_MESA_image_dma_buf_export", "EGL_KHR_gl_texture_2D_image", "EGL_KHR_surfaceless_context"] {
                if !ext.contains(need) {
                    bail!("EGL lacks {need}");
                }
            }
            if (egl.bind_api)(EGL_OPENGL_ES_API) == 0 {
                bail!("no OpenGL ES in EGL");
            }
            let config = if ext.contains("EGL_KHR_no_config_context") {
                std::ptr::null_mut()
            } else {
                // No windows here: the default surface type (windows) would match nothing.
                let attrs = [EGL_SURFACE_TYPE, 0, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE];
                let (mut config, mut n) = (std::ptr::null_mut(), 0);
                if (egl.choose_config)(display, attrs.as_ptr(), &mut config, 1, &mut n) == 0 || n == 0 {
                    bail!("no EGL config for OpenGL ES 2");
                }
                config
            };
            let images = Images::load(egl, ext.contains("EGL_EXT_image_dma_buf_import_modifiers"))?;
            let export_query: ExportQuery = std::mem::transmute(egl.need("eglExportDMABUFImageQueryMESA")?);
            let export: Export = std::mem::transmute(egl.need("eglExportDMABUFImageMESA")?);
            let ctx_attrs = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
            let context = (egl.create_context)(display, config, std::ptr::null_mut(), ctx_attrs.as_ptr());
            if context.is_null() {
                bail!("eglCreateContext failed ({:#x})", egl.error());
            }
            let release = || {
                (egl.make_current)(display, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            };
            if (egl.make_current)(display, std::ptr::null_mut(), std::ptr::null_mut(), context) == 0 {
                let e = egl.error();
                (egl.destroy_context)(display, context);
                bail!("eglMakeCurrent failed ({e:#x})");
            }
            let gl = glow::Context::from_loader_function(|name| egl.proc(name) as *const c_void);
            let set_up = (|| -> Result<_> {
                let yuv = egl::program(&gl, YUV, "", &["u_y", "u_uv", "u_m"])?;
                let external = if gl.supported_extensions().contains("GL_OES_EGL_image_external") {
                    Some(egl::program(&gl, EXTERNAL, "#extension GL_OES_EGL_image_external : require\n", &["u_t"])?)
                } else {
                    None
                };
                let quad = gl.create_buffer().map_err(|e| anyhow!("{e}"))?;
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad));
                let v: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];
                let bytes: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
                Ok((yuv, external, quad))
            })();
            let (yuv, external, quad) = match set_up {
                Ok(s) => s,
                Err(e) => {
                    release();
                    (egl.destroy_context)(display, context);
                    return Err(e);
                }
            };
            log::info!(
                "pictures are converted to RGB with OpenGL ES ({}, EGL {major}.{minor}, {}): VA-API has no video processing here",
                gl.get_parameter_string(glow::RENDERER),
                if by_device { render_node } else { "surfaceless" },
            );
            release();
            Ok(GlToRgb {
                display,
                context,
                gl,
                images,
                export_query,
                export,
                yuv,
                external,
                quad,
                targets: Vec::new(),
                split_failed: false,
                logged: false,
                egl,
            })
        }
    }

    /// The RGB picture of `pic`, in memory the compositor can show, kept alive while the returned
    /// slot is. None: every picture is still with the compositor (skip this one).
    pub fn convert(&mut self, pic: &Picture) -> Result<Option<Arc<Slot>>> {
        // SAFETY: our display and context.
        if unsafe { (self.egl.make_current)(self.display, std::ptr::null_mut(), std::ptr::null_mut(), self.context) } == 0 {
            bail!("eglMakeCurrent failed ({:#x})", self.egl.error());
        }
        let out = self.draw(pic);
        // SAFETY: as above; nothing stays current between pictures.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            (self.egl.make_current)(self.display, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        }
        out
    }

    fn draw(&mut self, pic: &Picture) -> Result<Option<Arc<Slot>>> {
        let ten_bit = pic.format == DRM_FORMAT_P010;
        if !(ten_bit || pic.format == DRM_FORMAT_NV12) || pic.planes.len() < 2 {
            bail!("a {} picture with {} plane(s)", fourcc_name(pic.format), pic.planes.len());
        }
        let Some(target) = self.target(pic.size)? else { return Ok(None) };
        let (fbo, slot) = (self.targets[target].fbo, self.targets[target].slot.clone());
        let planes: Vec<(i32, u32, u32, u64)> = pic.planes.iter().map(|p| (p.fd, p.offset, p.stride, p.modifier)).collect();
        let mut textures = Vec::new();
        let drawn = self.draw_into(fbo, pic, ten_bit, &planes, &mut textures);
        // SAFETY: GL calls on the current context; the textures are ours, done with once drawn
        // (and on an error part way).
        unsafe {
            if drawn.is_ok() {
                // Complete before the compositor reads it (no fence goes with the buffer).
                self.gl.finish();
            }
            for t in textures {
                self.gl.delete_texture(t);
            }
        }
        let how = drawn?;
        if !self.logged {
            self.logged = true;
            log::info!("RGB drawn from {how} into {} ({} plane(s), modifier {:#x})", fourcc_name(slot.format), slot.planes.len(), slot.modifier);
        }
        Ok(Some(slot))
    }

    /// Draws `pic` into `fbo`; the textures it makes go into `textures` (for the caller to delete).
    /// Says how it was imported.
    fn draw_into(&mut self, fbo: glow::NativeFramebuffer, pic: &Picture, ten_bit: bool, planes: &[(i32, u32, u32, u64)], textures: &mut Vec<glow::NativeTexture>) -> Result<String> {
        // SAFETY: GL calls on the current context; framebuffer, buffer and programs are ours.
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            self.gl.viewport(0, 0, pic.size.0 as i32, pic.size.1 as i32);
            self.gl.disable(glow::BLEND);
            self.gl.disable(glow::SCISSOR_TEST);
            if !self.split_failed {
                let (yf, uvf) = if ten_bit { (DRM_FORMAT_R16, DRM_FORMAT_GR1616) } else { (DRM_FORMAT_R8, DRM_FORMAT_GR88) };
                let half = (pic.size.0.div_ceil(2), pic.size.1.div_ceil(2));
                let y = self.images.dmabuf(self.egl, self.display, pic.size, yf, &planes[..1], None);
                let uv = y.and_then(|_| self.images.dmabuf(self.egl, self.display, half, uvf, &planes[1..2], None));
                match (y, uv) {
                    (Some(y), Some(uv)) => {
                        let ty = match self.images.texture(&self.gl, self.display, glow::TEXTURE_2D, y) {
                            Ok(t) => t,
                            Err(e) => {
                                (self.images.destroy_image)(self.display, uv);
                                return Err(e);
                            }
                        };
                        textures.push(ty);
                        let tuv = self.images.texture(&self.gl, self.display, glow::TEXTURE_2D, uv)?;
                        textures.push(tuv);
                        let p = &self.yuv;
                        self.gl.use_program(Some(p.prog));
                        self.gl.active_texture(glow::TEXTURE0);
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(ty));
                        self.gl.active_texture(glow::TEXTURE1);
                        self.gl.bind_texture(glow::TEXTURE_2D, Some(tuv));
                        self.gl.active_texture(glow::TEXTURE0);
                        self.gl.uniform_1_i32(p.extra[0].as_ref(), 0);
                        self.gl.uniform_1_i32(p.extra[1].as_ref(), 1);
                        self.gl.uniform_matrix_4_f32_slice(p.extra[2].as_ref(), false, &yuv_to_rgb(if ten_bit { 10 } else { 8 }, pic.full_range));
                        self.quad(p);
                        return Ok(format!("the video's planes ({} + {}, modifier {:#x})", fourcc_name(yf), fourcc_name(uvf), planes[0].3));
                    }
                    (y, _) => {
                        if let Some(y) = y {
                            (self.images.destroy_image)(self.display, y);
                        }
                        log::warn!("the driver won't import the video's planes one by one: whole pictures instead");
                        self.split_failed = true;
                    }
                }
            }
            let Some(p) = &self.external else {
                bail!("no way to draw {} pictures here (no GL_OES_EGL_image_external)", fourcc_name(pic.format));
            };
            let img = self
                .images
                .dmabuf(self.egl, self.display, pic.size, pic.format, &planes[..2], Some(pic.full_range))
                .ok_or_else(|| anyhow!("couldn't import a {} picture", fourcc_name(pic.format)))?;
            let t = self.images.texture(&self.gl, self.display, GL_TEXTURE_EXTERNAL_OES, img)?;
            textures.push(t);
            self.gl.use_program(Some(p.prog));
            self.gl.active_texture(glow::TEXTURE0);
            self.gl.bind_texture(GL_TEXTURE_EXTERNAL_OES, Some(t));
            self.gl.uniform_1_i32(p.extra[0].as_ref(), 0);
            self.quad(p);
            Ok(format!("whole {} pictures (the driver's colour conversion)", fourcc_name(pic.format)))
        }
    }

    /// The whole target, top row first: clip space y −1 is the buffer's first row, and the
    /// textures' v 0 their first row, so no flip.
    fn quad(&self, p: &Prog) {
        // SAFETY: GL calls on the current context; the program and buffer are ours.
        unsafe {
            self.gl.uniform_4_f32(p.dst.as_ref(), -1.0, -1.0, 1.0, 1.0);
            self.gl.uniform_4_f32(p.src.as_ref(), 0.0, 0.0, 1.0, 1.0);
            self.gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.quad));
            self.gl.enable_vertex_attrib_array(0);
            self.gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 8, 0);
            self.gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }

    /// A target of `size` the compositor has let go of (or a new one), by index. None: they're
    /// all out.
    fn target(&mut self, size: (u32, u32)) -> Result<Option<usize>> {
        // Free ones of another size (a resize leaves them behind), and spares past a few.
        let mut spare = 0;
        let mut i = 0;
        while i < self.targets.len() {
            let t = &self.targets[i];
            let surplus = t.free() && (t.slot.size != size || { spare += 1; spare > SPARE_SLOTS });
            if surplus {
                let t = self.targets.swap_remove(i);
                self.drop_target(t);
            } else {
                i += 1;
            }
        }
        if let Some(i) = self.targets.iter().position(|t| t.slot.size == size && t.free()) {
            return Ok(Some(i));
        }
        if self.targets.len() >= MAX_SLOTS {
            return Ok(None);
        }
        let t = self.new_target(size)?;
        self.targets.push(t);
        Ok(Some(self.targets.len() - 1))
    }

    fn new_target(&self, (w, h): (u32, u32)) -> Result<Target> {
        // SAFETY: GL and EGL calls on the current context; the image is ours and goes once
        // exported (the dmabuf keeps the texture's memory).
        unsafe {
            let gl = &self.gl;
            let tex = gl.create_texture().map_err(|e| anyhow!("{e}"))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            for (p, v) in [(glow::TEXTURE_MIN_FILTER, glow::NEAREST), (glow::TEXTURE_MAG_FILTER, glow::NEAREST)] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
            }
            gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA as i32, w as i32, h as i32, 0, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(None));
            let fbo = match gl.create_framebuffer() {
                Ok(f) => f,
                Err(e) => {
                    gl.delete_texture(tex);
                    bail!("{e}");
                }
            };
            let cleanup = || {
                gl.delete_framebuffer(fbo);
                gl.delete_texture(tex);
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                cleanup();
                bail!("can't draw into a {w}x{h} RGBA texture ({status:#x})");
            }
            let attrs = [EGL_GL_TEXTURE_LEVEL_KHR, 0, EGL_NONE];
            let img = (self.images.create_image)(self.display, self.context, EGL_GL_TEXTURE_2D_KHR, tex.0.get() as usize as *mut c_void, attrs.as_ptr());
            if img.is_null() {
                cleanup();
                bail!("no EGL image of the RGB texture ({:#x})", self.egl.error());
            }
            let (mut format, mut n, mut modifiers) = (0, 0, [DRM_FORMAT_MOD_INVALID; 4]);
            let queried = (self.export_query)(self.display, img, &mut format, &mut n, modifiers.as_mut_ptr()) != 0 && (1..=4).contains(&n);
            let (mut fds, mut strides, mut offsets) = ([-1; 4], [0; 4], [0; 4]);
            let exported = queried && (self.export)(self.display, img, fds.as_mut_ptr(), strides.as_mut_ptr(), offsets.as_mut_ptr()) != 0;
            let error = self.egl.error();
            (self.images.destroy_image)(self.display, img);
            // Ours from here, whatever happens next: each fd once (a driver could repeat one).
            let mut owned: Vec<Option<OwnedFd>> = Vec::new();
            for (i, &fd) in fds.iter().enumerate() {
                let repeat = fds[..i].contains(&fd);
                owned.push((fd >= 0 && !repeat).then(|| OwnedFd::from_raw_fd(fd)));
            }
            let n = n.clamp(0, 4) as usize;
            let Some(first) = owned[0].take().filter(|_| exported) else {
                cleanup();
                bail!("couldn't export the RGB texture as a dmabuf ({n} plane(s), {error:#x})");
            };
            // Planes after the first in the same buffer come as -1 (the extension's words): that
            // buffer again.
            let mut planes = Vec::new();
            for i in 0..n {
                let fd = if i == 0 { first.try_clone() } else { owned[i].take().map(Ok).unwrap_or_else(|| first.try_clone()) };
                match fd {
                    Ok(fd) => planes.push((fd, offsets[i] as u32, strides[i] as u32)),
                    Err(e) => {
                        cleanup();
                        bail!("couldn't keep the RGB texture's dmabuf: {e}");
                    }
                }
            }
            // Opaque: the shader writes alpha 1, and the compositor needn't blend.
            let format = match format as u32 {
                DRM_FORMAT_ABGR8888 => DRM_FORMAT_XBGR8888,
                DRM_FORMAT_ARGB8888 => DRM_FORMAT_XRGB8888,
                f => f,
            };
            Ok(Target { slot: Arc::new(Slot { planes, modifier: modifiers[0], format, size: (w, h) }), tex, fbo })
        }
    }

    fn drop_target(&self, t: Target) {
        // SAFETY: GL objects of ours, on the current context; the slot's memory stays with
        // whoever still holds its dmabuf.
        unsafe {
            self.gl.delete_framebuffer(t.fbo);
            self.gl.delete_texture(t.tex);
        }
    }
}

impl Drop for GlToRgb {
    fn drop(&mut self) {
        // SAFETY: our display and context; slots still out keep their dmabufs.
        unsafe {
            if (self.egl.make_current)(self.display, std::ptr::null_mut(), std::ptr::null_mut(), self.context) != 0 {
                for t in std::mem::take(&mut self.targets) {
                    self.drop_target(t);
                }
                self.gl.delete_buffer(self.quad);
                self.gl.delete_program(self.yuv.prog);
                if let Some(p) = &self.external {
                    self.gl.delete_program(p.prog);
                }
            }
            (self.egl.make_current)(self.display, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            (self.egl.destroy_context)(self.display, self.context);
        }
    }
}

/// The EGL device whose render node is `render_node`. None: no device can say its render node
/// (EGL_EXT_device_drm_render_node), so any will do; an error if some can and none is this one.
fn device_for(egl: &Egl, render_node: &str) -> Result<Option<EGLDevice>> {
    // SAFETY: EGL_EXT_device_enumeration / EGL_EXT_device_query with their specified signatures.
    unsafe {
        let query: unsafe extern "C" fn(EGLint, *mut EGLDevice, *mut EGLint) -> EGLBoolean = std::mem::transmute(egl.need("eglQueryDevicesEXT")?);
        let string: unsafe extern "C" fn(EGLDevice, EGLint) -> *const c_char = std::mem::transmute(egl.need("eglQueryDeviceStringEXT")?);
        let mut devices = vec![std::ptr::null_mut(); 16];
        let mut n = 0;
        if query(devices.len() as i32, devices.as_mut_ptr(), &mut n) == 0 {
            bail!("eglQueryDevicesEXT failed ({:#x})", egl.error());
        }
        devices.truncate(n.max(0) as usize);
        let want = std::fs::canonicalize(render_node).ok();
        let mut named = false;
        for d in devices {
            if !cstr(string(d, EGL_EXTENSIONS)).contains("EGL_EXT_device_drm_render_node") {
                continue;
            }
            let node = cstr(string(d, EGL_DRM_RENDER_NODE_FILE_EXT));
            if node.is_empty() {
                continue;
            }
            named = true;
            if node == render_node || (want.is_some() && std::fs::canonicalize(&node).ok() == want) {
                return Ok(Some(d));
            }
        }
        if named {
            bail!("no EGL device for {render_node}");
        }
        Ok(None)
    }
}
