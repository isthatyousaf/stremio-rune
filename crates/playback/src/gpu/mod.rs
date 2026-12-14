//! Offscreen libmpv OpenGL rendering. When Rune's Vulkan device can import
//! an exported texture the video never needs a CPU pixel buffer.
mod context;
mod hdr;

use glow::HasContext;
use std::{os::fd::OwnedFd, ptr, sync::Arc};

use crate::{
    Shared, ffi,
    render::{ImportChange, param},
};
use context::Context;

/// A single-plane RGB image shared with EGL. The consumer owns the fd.
pub struct ExportedImage {
    /// DMA-BUF handle.
    pub fd: OwnedFd,
    /// Width and height in physical pixels.
    pub size: [u32; 2],
    /// DRM pixel format.
    pub fourcc: u32,
    /// Driver's explicit memory layout.
    pub modifier: u64,
    /// Byte offset of the plane.
    pub offset: u32,
    /// Bytes per row.
    pub stride: u32,
}

/// The consumer owns this callback until the GPU is finished reading a
/// frame. It can drop the callback for an unused frame, or report a failed
/// import to request a redraw through the pixel-buffer path.
pub type OnRead = Box<dyn FnOnce(Result<(), String>) + Send>;

/// Repeatedly submit the same imported texture, each time with a new frame ID.
pub type Presenter = Box<dyn Fn(u64, OnRead) -> Result<(), String>>;

/// Import an image once, then present it repeatedly as its content changes.
pub type Import = Box<dyn Fn(ExportedImage) -> Option<Presenter> + Send>;

/// The window's import capabilities, resolved at the first frame. A file
/// opened at startup can create a player before Rune has a Vulkan device.
pub struct ImportTarget {
    /// Render node selected by Vulkan.
    pub render_node: std::path::PathBuf,
    /// Explicit DRM (fourcc, modifier) pairs advertised by the consumer.
    pub formats: Vec<(u32, u64)>,
}

/// Select a rendering path at player creation. A missing GL driver always
/// falls back to the mpv software renderer.
#[derive(Default)]
pub enum VideoOutput {
    /// Use the portable RGBA software renderer.
    #[default]
    Software,
    /// Render and tone map on the GPU, returning RGBA pixels to the caller.
    OpenGl,
    /// Try to display shared DMA-BUFs. Return None for an unsupported buffer
    /// to use OpenGL with pixel readback instead.
    Shared {
        /// Peak of an extended linear scRGB display, in nits. None for SDR.
        peak_nits: Option<u16>,
        /// Query the window on the render thread. None defers the choice until
        /// a later frame, so playback can start while the window is opening.
        target: Box<dyn Fn() -> Option<ImportTarget> + Send>,
        /// Callback for each new buffer.
        import: Import,
    },
}

impl VideoOutput {
    pub(crate) fn hdr_peak(&self) -> Option<u16> {
        match self {
            Self::Shared {
                peak_nits: Some(peak @ 204..=10_000),
                ..
            } => Some(*peak),
            _ => None,
        }
    }
}

/// How the most recently rendered frame reached the UI.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renderer {
    /// Software conversion and scaling.
    #[default]
    Software,
    /// GPU rendering with RGBA pixel readback.
    OpenGl,
    /// Shared GPU image, without a host pixel copy.
    DmaBuf,
    /// Shared FP16 video for an extended linear display, with its peak in nits.
    Hdr(u16),
}

impl Renderer {
    /// This frame belongs to the consumer's native surface.
    pub fn shared(self) -> bool {
        matches!(self, Self::DmaBuf | Self::Hdr(_))
    }
}

// The surface typically retains the latest frame and one earlier frame
// may still be in flight. The pool is bounded even when the UI stalls.
const MAX_SHARED: usize = 4;
struct Target {
    texture: glow::Texture,
    fbo: glow::Framebuffer,
    size: [u32; 2],
    present: Option<Presenter>,
    lease: Arc<()>,
}

impl Target {
    fn create(
        ctx: &Context,
        size: [u32; 2],
        format: u32,
        image: Option<&ExportedImage>,
    ) -> Option<Self> {
        let gl = &ctx.gl;
        let [w, h] = size;
        // SAFETY: GL 4.2 is current on this thread. All objects are created
        // in that context, checked for completeness and deleted before it
        // goes away. Width and height are capped by render::fit.
        unsafe {
            let texture = gl.create_texture().ok()?;
            let Ok(fbo) = gl.create_framebuffer() else {
                gl.delete_texture(texture);
                return None;
            };
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            if let Some(image) = image {
                if !ctx.bind(image) {
                    gl.bind_texture(glow::TEXTURE_2D, None);
                    gl.delete_framebuffer(fbo);
                    gl.delete_texture(texture);
                    return None;
                }
            } else {
                gl.tex_storage_2d(glow::TEXTURE_2D, 1, format, w as i32, h as i32);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let ready =
                gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if !ready {
                gl.delete_framebuffer(fbo);
                gl.delete_texture(texture);
                return None;
            }
            Some(Self {
                texture,
                fbo,
                size,
                present: None,
                lease: Arc::new(()),
            })
        }
    }

    fn release(self, gl: &glow::Context) {
        // SAFETY: called once with the creating context current. Exported
        // DMA-BUFs retain their own reference to the backing memory.
        unsafe {
            gl.delete_framebuffer(self.fbo);
            gl.delete_texture(self.texture);
        }
    }
}

// A driver's preferred EGL export modifier can differ from every layout
// supported by Vulkan. Allocate once per pool entry with Vulkan's actual
// modifiers, then import that same buffer into both APIs.
struct Allocator {
    node: gbm::Device<std::fs::File>,
    modifiers: Vec<u64>,
    format: gbm::Format,
}

impl Allocator {
    fn new(output: &VideoOutput, target: ImportTarget) -> Option<Self> {
        let format = if output.hdr_peak().is_some() {
            gbm::Format::Abgr16161616f
        } else {
            gbm::Format::Abgr8888
        };
        let ImportTarget {
            render_node,
            formats,
        } = target;
        let modifiers: Vec<_> = formats
            .into_iter()
            .filter_map(|(fourcc, modifier)| (fourcc == format as u32).then_some(modifier))
            .collect();
        if modifiers.is_empty() {
            return None;
        }
        let fd = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(render_node)
            .ok()?;
        let node = gbm::Device::new(fd).ok()?;
        Some(Self {
            node,
            format,
            modifiers,
        })
    }

    fn target(&self, ctx: &Context, size: [u32; 2], import: &Import) -> Option<Target> {
        let bo = self
            .node
            .create_buffer_object_with_modifiers2::<()>(
                size[0],
                size[1],
                self.format,
                self.modifiers.iter().copied().map(Into::into),
                gbm::BufferObjectFlags::RENDERING,
            )
            .ok()?;
        let modifier = u64::from(bo.modifier());
        if bo.plane_count() != 1 || !self.modifiers.contains(&modifier) {
            return None;
        }
        let plane = ExportedImage {
            fd: bo.fd_for_plane(0).ok()?,
            size,
            fourcc: self.format as u32,
            modifier,
            offset: bo.offset(0),
            stride: bo.stride_for_plane(0),
        };
        let mut target = Target::create(ctx, size, 0, Some(&plane))?;
        target.present = import(plane);
        if target.present.is_none() {
            target.release(&ctx.gl);
            return None;
        }
        Some(target)
    }
}

// Consumers can either report completion or just discard an unread frame.
// In both cases, free the slot before waking a stalled HDR producer.
struct Lease {
    token: Option<Arc<()>>,
    owner: std::sync::Weak<Shared>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.token.take();
        if let Some(shared) = self.owner.upgrade() {
            shared.render.buffer_released();
        }
    }
}

enum Sharing {
    Pending,
    Ready(Allocator),
    Unavailable,
}

pub(crate) struct Gpu {
    context: Context,
    output: VideoOutput,
    sharing: Sharing,
    pool: Vec<Target>,
    scratch: Option<Target>,
    hdr: Option<hdr::Hdr>,
}

impl Gpu {
    pub fn new(output: VideoOutput) -> Option<Self> {
        if matches!(output, VideoOutput::Software) {
            return None;
        }
        let context = Context::new()?;
        // Check framebuffer support before selecting libmpv's rendering API.
        Target::create(&context, [16, 16], glow::RGBA8, None)?.release(&context.gl);
        let hdr = match output.hdr_peak() {
            None => None,
            Some(peak) => Some(hdr::Hdr::new(&context, peak)?),
        };
        Some(Self {
            context,
            output,
            sharing: Sharing::Pending,
            scratch: None,
            hdr,
            pool: Vec::new(),
        })
    }

    pub fn name(&self) -> &str {
        &self.context.name
    }

    pub fn init_params(&self) -> ffi::GlInit {
        ffi::GlInit {
            get_proc_address: context::get_proc_address,
            context: ptr::null_mut(),
        }
    }

    fn clear(&mut self) {
        for target in self.pool.drain(..) {
            target.release(&self.context.gl);
        }
        if let Some(target) = self.scratch.take() {
            target.release(&self.context.gl);
        }
    }

    pub fn reconfigure(&mut self, change: ImportChange) {
        self.clear();
        self.sharing = match change {
            ImportChange::Recreate => Sharing::Pending,
            ImportChange::Disable => Sharing::Unavailable,
        };
    }

    pub fn change_target(&mut self, target: crate::display::Target) -> bool {
        let VideoOutput::Shared { peak_nits, .. } = &mut self.output else {
            return target.0.is_none();
        };
        if let Some(old) = self.hdr.take() {
            old.release(&self.context.gl);
        }
        self.hdr = target.0.and_then(|peak| hdr::Hdr::new(&self.context, peak));
        *peak_nits = self.hdr.as_ref().map(|hdr| hdr.peak);
        self.reconfigure(ImportChange::Recreate);
        self.output.hdr_peak() == target.0
    }

    fn free_target(&self) -> Option<usize> {
        self.pool
            .iter()
            .position(|t| Arc::strong_count(&t.lease) == 1)
    }

    fn shared_target(&mut self, size: [u32; 2]) -> Option<usize> {
        let VideoOutput::Shared { target, import, .. } = &self.output else {
            return None;
        };
        if matches!(self.sharing, Sharing::Pending) {
            let device = target()?;
            self.sharing =
                Allocator::new(&self.output, device).map_or(Sharing::Unavailable, Sharing::Ready);
        }
        let Sharing::Ready(allocator) = &self.sharing else {
            return None;
        };
        if let Some(index) = self.free_target() {
            return Some(index);
        }
        if self.pool.len() == MAX_SHARED {
            return None;
        }
        let Some(target) = allocator.target(&self.context, size, import) else {
            self.sharing = Sharing::Unavailable;
            return None;
        };
        self.pool.push(target);
        Some(self.pool.len() - 1)
    }

    pub fn draw(
        &mut self,
        ctx: *mut ffi::mpv_render_context,
        shared: &Arc<Shared>,
        size: [u32; 2],
        serial: u64,
        generation: u64,
        pixels: &mut Vec<u8>,
    ) -> Option<Renderer> {
        if self
            .pool
            .first()
            .or(self.scratch.as_ref())
            .is_some_and(|t| t.size != size)
        {
            self.clear();
        }
        let mut index = self.shared_target(size);
        if self.hdr.is_some() && index.is_none() && matches!(self.sharing, Sharing::Ready(_)) {
            // A full pool is transient. Preserve the last scRGB picture and
            // repaint on release. Check again after arming to avoid losing
            // a notification if the consumer just returned a slot.
            shared.render.wait_for_buffer(true);
            index = self.free_target();
            if index.is_none() {
                skip_frame(ctx);
                return None;
            }
            shared.render.wait_for_buffer(false);
        }
        let t = match index {
            Some(index) => &self.pool[index],
            None => {
                if self.scratch.is_none() {
                    self.scratch = Target::create(&self.context, size, glow::RGBA8, None);
                }
                self.scratch.as_ref()?
            }
        };
        let [w, h] = size;
        let (fbo, format, mut depth) = if let Some(hdr) = &mut self.hdr {
            (hdr.framebuffer(&self.context, size)?, glow::RGBA16F, 16i32)
        } else {
            (t.fbo, glow::RGBA8, 8i32)
        };
        let mut framebuffer = ffi::GlFramebuffer {
            fbo: fbo.0.get() as i32,
            w: w as i32,
            h: h as i32,
            internal_format: format as i32,
        };
        let mut params = [
            param(ffi::RENDER_PARAM_OPENGL_FBO, (&raw mut framebuffer).cast()),
            param(ffi::RENDER_PARAM_DEPTH, (&raw mut depth).cast()),
            param(ffi::RENDER_PARAM_INVALID, ptr::null_mut()),
        ];
        // SAFETY: mpv owns this render context. Its GL context is current,
        // the target is idle and the parameter list lives through the call.
        if unsafe { ffi::mpv_render_context_render(ctx, params.as_mut_ptr()) } < 0 {
            return None;
        }
        let gl = &self.context.gl;
        if let Some(present) = &t.present {
            if let Some(hdr) = &self.hdr {
                hdr.write(gl, t, hdr::Output::ScRgb);
            }
            // SAFETY: complete GL writes before Vulkan acquires the buffer.
            // Do not depend on the driver's implicit cross-API synchronization.
            unsafe { gl.finish() };
            let lease = Lease {
                token: Some(t.lease.clone()),
                owner: Arc::downgrade(shared),
            };
            let done: OnRead = Box::new(move |result| {
                if result.is_err()
                    && let Some(shared) = lease.owner.upgrade()
                {
                    shared.render.reject_import(generation);
                }
                drop(lease);
            });
            if !shared.render.current(generation) {
                return None;
            }
            if present(serial, done).is_ok() {
                return Some(
                    self.hdr
                        .as_ref()
                        .map_or(Renderer::DmaBuf, |hdr| Renderer::Hdr(hdr.peak)),
                );
            }
            self.sharing = Sharing::Unavailable;
        }
        if let Some(hdr) = &self.hdr {
            let output = match shared.state().transfer.as_deref() {
                Some("pq" | "hlg") => hdr::Output::ToneMap,
                _ => hdr::Output::Sdr,
            };
            hdr.write(gl, t, output);
        }
        pixels.resize(w as usize * h as usize * 4, 0);
        // SAFETY: GL_RGBA/UNSIGNED_BYTE writes exactly four bytes per
        // pixel. Reset pack state because libmpv also uses this context.
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(t.fbo));
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
            gl.pixel_store_i32(glow::PACK_ROW_LENGTH, 0);
            gl.pixel_store_i32(glow::PACK_SKIP_PIXELS, 0);
            gl.pixel_store_i32(glow::PACK_SKIP_ROWS, 0);
            gl.read_pixels(
                0,
                0,
                w as i32,
                h as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(pixels)),
            );
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
        Some(Renderer::OpenGl)
    }
}

pub(crate) fn skip_frame(ctx: *mut ffi::mpv_render_context) {
    let mut skip = 1i32;
    let mut params = [
        param(ffi::RENDER_PARAM_SKIP_RENDERING, (&raw mut skip).cast()),
        param(ffi::RENDER_PARAM_INVALID, ptr::null_mut()),
    ];
    // SAFETY: the render thread owns the current GL context. mpv consumes
    // the pending update without requiring a framebuffer in skip mode.
    unsafe { ffi::mpv_render_context_render(ctx, params.as_mut_ptr()) };
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.clear();
        if let Some(hdr) = self.hdr.take() {
            hdr.release(&self.context.gl);
        }
    }
}
