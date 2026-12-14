//! A surfaceless EGL context owned exclusively by the mpv render thread.
//! No connection to the user's X11 or Wayland display is required.
use std::{
    ffi::{CStr, c_char, c_void},
    os::fd::AsRawFd,
    ptr,
    sync::OnceLock,
};

use glow::HasContext;
use khronos_egl as egl;

use super::ExportedImage;

type Api = egl::DynamicInstance<egl::EGL1_5>;
const SURFACELESS_MESA: egl::Enum = 0x31dd;

fn api() -> Option<&'static Api> {
    static EGL: OnceLock<Option<Api>> = OnceLock::new();
    EGL.get_or_init(|| {
        // SAFETY: the system EGL loader supplies the EGL 1.5 ABI. Keeping
        // it loaded also keeps all extension function pointers valid.
        unsafe { Api::load_required().ok() }
    })
    .as_ref()
}

fn lookup(name: &str) -> *const c_void {
    api()
        .and_then(|a| a.get_proc_address(name))
        .map_or(ptr::null(), |f| f as *const c_void)
}

pub(super) unsafe extern "C" fn get_proc_address(
    _: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    if name.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: mpv_opengl_init_params supplies a NUL-terminated GL name.
    unsafe { CStr::from_ptr(name) }
        .to_str()
        .map_or(ptr::null_mut(), |s| lookup(s).cast_mut())
}

pub(super) struct Context {
    pub gl: glow::Context,
    pub name: String,
    _current: Current,
}

/// This object never crosses threads. Destroying another player's context
/// (or terminating this shared EGLDisplay) while switching episodes is unsafe.
struct Current {
    api: &'static Api,
    display: egl::Display,
    handle: egl::Context,
}

impl Drop for Current {
    fn drop(&mut self) {
        let _ = self.api.make_current(self.display, None, None, None);
        let _ = self.api.destroy_context(self.display, self.handle);
        let _ = self.api.release_thread();
    }
}

impl Context {
    pub fn new() -> Option<Self> {
        let api = api()?;
        // SAFETY: EGL_MESA_platform_surfaceless requires EGL_DEFAULT_DISPLAY
        // and a terminated, empty attribute list.
        let display = unsafe {
            api.get_platform_display(SURFACELESS_MESA, ptr::null_mut(), &[egl::ATTRIB_NONE])
        }
        .ok()?;
        api.initialize(display).ok()?;
        api.bind_api(egl::OPENGL_API).ok()?;
        let config = api
            .choose_first_config(
                display,
                &[
                    egl::RENDERABLE_TYPE,
                    egl::OPENGL_BIT,
                    egl::SURFACE_TYPE,
                    egl::PBUFFER_BIT,
                    egl::RED_SIZE,
                    8,
                    egl::GREEN_SIZE,
                    8,
                    egl::BLUE_SIZE,
                    8,
                    egl::NONE,
                ],
            )
            .ok()??;
        let handle = api
            .create_context(
                display,
                config,
                None,
                &[
                    egl::CONTEXT_MAJOR_VERSION,
                    4,
                    egl::CONTEXT_MINOR_VERSION,
                    2,
                    egl::CONTEXT_OPENGL_PROFILE_MASK,
                    egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
                    egl::NONE,
                ],
            )
            .ok()?;
        let current = Current {
            api,
            display,
            handle,
        };
        api.make_current(display, None, None, Some(handle)).ok()?;
        // SAFETY: the specified OpenGL 4.2 context is now current on this
        // dedicated thread and the EGL loader outlives its GL dispatch table.
        let gl = unsafe { glow::Context::from_loader_function(lookup) };
        // SAFETY: GL_RENDERER is a valid string query on a current context.
        let name = unsafe { gl.get_parameter_string(glow::RENDERER) };
        let lower = name.to_ascii_lowercase();
        if name.is_empty()
            || [
                "llvmpipe",
                "softpipe",
                "swrast",
                "swiftshader",
                "software rasterizer",
            ]
            .iter()
            .any(|s| lower.contains(s))
        {
            return None;
        }
        Some(Self {
            gl,
            name,
            _current: current,
        })
    }

    /// Attach a DMA-BUF allocated with an explicit Vulkan-compatible layout
    /// to the currently bound, newly created GL_TEXTURE_2D.
    pub fn bind(&self, plane: &ExportedImage) -> bool {
        const LINUX_DMA_BUF: egl::Enum = 0x3270;
        const DRM_FOURCC: egl::Attrib = 0x3271;
        const FD: egl::Attrib = 0x3272;
        const OFFSET: egl::Attrib = 0x3273;
        const PITCH: egl::Attrib = 0x3274;
        const MOD_LO: egl::Attrib = 0x3443;
        const MOD_HI: egl::Attrib = 0x3444;
        type ImageTarget = unsafe extern "system" fn(u32, *mut c_void);
        let Current { api, display, .. } = &self._current;
        if !self.gl.supported_extensions().contains("GL_OES_EGL_image")
            || !api
                .query_string(Some(*display), egl::EXTENSIONS)
                .is_ok_and(|e| {
                    e.to_bytes()
                        .split(|&b| b == b' ')
                        .any(|e| e == b"EGL_EXT_image_dma_buf_import_modifiers")
                })
        {
            return false;
        }
        let Some(bind) = api.get_proc_address("glEGLImageTargetTexture2DOES") else {
            return false;
        };
        // SAFETY: EGL_EXT_image_dma_buf_import requires EGL_NO_CONTEXT and
        // a null EGLClientBuffer. The driver borrows the fd for this call.
        let (context, buffer) = unsafe {
            (
                egl::Context::from_ptr(egl::NO_CONTEXT),
                egl::ClientBuffer::from_ptr(ptr::null_mut()),
            )
        };
        let Ok(image) = api.create_image(
            *display,
            context,
            LINUX_DMA_BUF,
            buffer,
            &[
                egl::WIDTH as _,
                plane.size[0] as _,
                egl::HEIGHT as _,
                plane.size[1] as _,
                DRM_FOURCC,
                plane.fourcc as _,
                FD,
                plane.fd.as_raw_fd() as _,
                OFFSET,
                plane.offset as _,
                PITCH,
                plane.stride as _,
                MOD_LO,
                plane.modifier as u32 as _,
                MOD_HI,
                (plane.modifier >> 32) as _,
                egl::ATTRIB_NONE,
            ],
        ) else {
            return false;
        };
        // SAFETY: the context advertises GL_OES_EGL_image. The function
        // signature is specified by that extension. The bound 2D texture
        // retains its reference to the storage after eglDestroyImage.
        unsafe {
            let bind = std::mem::transmute::<extern "system" fn(), ImageTarget>(bind);
            bind(glow::TEXTURE_2D, image.as_ptr());
        }
        let _ = api.destroy_image(*display, image);
        // Target::create also checks framebuffer completeness.
        true
    }
}
