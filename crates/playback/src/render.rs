//! The render thread owns the mpv renderer and its optional OpenGL context.

use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::mpv::{Mpv, error_string};
use crate::{Error, Renderer, Shared, VideoOutput, display::Target, ffi, gpu::Gpu};

/// One decoded and scaled video frame.
///
/// `pixels` is tightly packed RGBA8 (`width * 4` bytes per row, alpha always
/// 255). The frame already has the video's display aspect ratio and fits
/// inside the player's maximum frame size, so it can be drawn centered and
/// scaled without further aspect correction.
#[derive(Clone, PartialEq, Eq)]
pub struct VideoFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Increases with every published frame of this player.
    pub serial: u64,
    /// RGBA8 pixel data, `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}

/// State shared between the player, the event thread and the render thread.
pub(crate) struct RenderShared {
    signal: Mutex<Signal>,
    wake: Condvar,
    frame: Mutex<Option<Arc<VideoFrame>>>,
    recycled: Mutex<Vec<u8>>,
    /// Bumped by `clear`; a render started before a clear is discarded.
    generation: AtomicU64,
}

pub(crate) enum ImportChange {
    Recreate,
    Disable,
}

struct Signal {
    requested: Option<Target>,
    prepared: Option<Target>,
    import: Option<ImportChange>,
    waiting_for_buffer: bool,
    update: bool,
    redraw: bool,
    shutdown: bool,
    video: Option<(u32, u32)>,
    max: (u32, u32),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RenderShared {
    pub fn new(max: (u32, u32)) -> Self {
        Self {
            signal: Mutex::new(Signal {
                requested: None,
                prepared: None,
                import: None,
                waiting_for_buffer: false,
                update: false,
                redraw: false,
                shutdown: false,
                video: None,
                max,
            }),
            wake: Condvar::new(),
            frame: Mutex::new(None),
            recycled: Mutex::new(Vec::new()),
            generation: AtomicU64::new(0),
        }
    }

    fn poke(&self, f: impl FnOnce(&mut Signal)) {
        f(&mut lock(&self.signal));
        self.wake.notify_one();
    }

    pub fn set_video_size(&self, size: Option<(u32, u32)>) {
        if size.is_none() {
            self.clear();
        }
        self.poke(|s| {
            if s.video != size {
                s.video = size;
                s.redraw = true;
            }
        });
    }

    pub fn set_max_size(&self, max: (u32, u32)) {
        self.poke(|s| {
            if s.max != max {
                s.max = max;
                s.redraw = true;
            }
        });
    }

    pub fn shutdown(&self) {
        self.poke(|s| s.shutdown = true);
    }

    pub fn current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == generation
    }

    pub fn request_target(&self, target: Target) {
        let mut s = lock(&self.signal);
        self.generation.fetch_add(1, Ordering::SeqCst);
        s.prepared = None;
        s.requested = Some(target);
    }

    pub fn requested_target(&self) -> Option<Target> {
        lock(&self.signal).requested
    }

    pub fn target_ready(&self, requested: Target, prepared: Target) {
        self.poke(|s| {
            if s.requested == Some(requested) {
                s.requested = None;
                s.prepared = Some(prepared);
                s.waiting_for_buffer = false;
                s.redraw = true;
            }
        });
    }

    pub fn recreate_imports(&self) {
        self.poke(|s| {
            self.generation.fetch_add(1, Ordering::SeqCst);
            s.import = Some(ImportChange::Recreate);
            s.waiting_for_buffer = false;
            s.redraw = true;
        });
    }

    pub fn reject_import(&self, generation: u64) {
        self.poke(|s| {
            if self.current(generation) {
                s.import = Some(ImportChange::Disable);
                s.redraw = true;
            }
        });
    }

    pub fn wait_for_buffer(&self, waiting: bool) {
        lock(&self.signal).waiting_for_buffer = waiting;
    }

    pub fn buffer_released(&self) {
        let mut s = lock(&self.signal);
        if std::mem::take(&mut s.waiting_for_buffer) {
            s.redraw = true;
            self.wake.notify_one();
        }
    }

    /// Drops the current frame (new file, stop) and discards in-flight renders.
    pub fn clear(&self) {
        let mut slot = lock(&self.frame);
        self.generation.fetch_add(1, Ordering::SeqCst);
        *slot = None;
    }

    pub fn take(&self) -> Option<Arc<VideoFrame>> {
        lock(&self.frame).take()
    }

    pub fn recycle(&self, pixels: Vec<u8>) {
        *lock(&self.recycled) = pixels;
    }

    pub fn latest(&self) -> Option<Arc<VideoFrame>> {
        lock(&self.frame).clone()
    }
}

/// Created, used and destroyed on the same thread.
pub(crate) struct RenderContext {
    ctx: *mut ffi::mpv_render_context,
    gpu: Option<Gpu>,
    // Kept alive until after `mpv_render_context_free`: the update callback
    // dereferences `shared`, and the context must be freed before the core.
    shared: Arc<Shared>,
    mpv: Arc<Mpv>,
}

impl RenderContext {
    pub fn new(mpv: Arc<Mpv>, shared: Arc<Shared>, output: VideoOutput) -> Result<Self, Error> {
        let mut gpu = Gpu::new(output);
        let mut ctx = ptr::null_mut();
        if let Some(gl) = &gpu {
            let mut init = gl.init_params();
            let mut params = [
                param(
                    ffi::RENDER_PARAM_API_TYPE,
                    c"opengl".as_ptr().cast_mut().cast(),
                ),
                param(ffi::RENDER_PARAM_OPENGL_INIT_PARAMS, (&raw mut init).cast()),
                param(ffi::RENDER_PARAM_INVALID, ptr::null_mut()),
            ];
            // SAFETY: EGL is current. The callback uses the process EGL loader,
            // and the init parameter is borrowed only for this call.
            let code =
                unsafe { ffi::mpv_render_context_create(&mut ctx, mpv.raw(), params.as_mut_ptr()) };
            if code < 0 {
                gpu = None;
                ctx = ptr::null_mut();
            } else {
                let mut state = shared.state();
                state.renderer = Renderer::OpenGl;
                state.gpu = Some(Arc::from(gl.name()));
            }
        }
        if gpu.is_none() {
            ctx = Self::software(&mpv)?;
        }
        let this = Self {
            ctx,
            gpu,
            shared,
            mpv,
        };
        // SAFETY: `this.shared` outlives the context (freed first in Drop).
        unsafe {
            ffi::mpv_render_context_set_update_callback(
                ctx,
                Some(on_update),
                Arc::as_ptr(&this.shared).cast_mut().cast(),
            );
        }
        Ok(this)
    }

    fn software(mpv: &Mpv) -> Result<*mut ffi::mpv_render_context, Error> {
        let mut params = [
            ffi::mpv_render_param {
                kind: ffi::RENDER_PARAM_API_TYPE,
                data: c"sw".as_ptr().cast_mut().cast(),
            },
            ffi::mpv_render_param {
                kind: ffi::RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        let mut ctx = ptr::null_mut();
        // SAFETY: valid initialized handle and an INVALID-terminated param list.
        let code =
            unsafe { ffi::mpv_render_context_create(&mut ctx, mpv.raw(), params.as_mut_ptr()) };
        if code < 0 {
            return Err(Error::Init(format!(
                "render context: {}",
                error_string(code)
            )));
        }
        Ok(ctx)
    }

    fn update(&self) -> u64 {
        // SAFETY: valid context, called only from the render thread.
        unsafe { ffi::mpv_render_context_update(self.ctx) }
    }

    /// Renders the current video frame into `buf` as packed "rgb0".
    fn render(&self, width: u32, height: u32, buf: &mut [u8]) -> bool {
        let (Ok(w), Ok(h)) = (c_int::try_from(width), c_int::try_from(height)) else {
            return false;
        };
        // libmpv requires the pointer and stride aligned to the 4-byte pixel size.
        if buf.len() != width as usize * height as usize * 4 || buf.as_ptr().align_offset(4) != 0 {
            return false;
        }
        let mut size = [w, h];
        let mut stride = width as usize * 4;
        let mut params = [
            param(ffi::RENDER_PARAM_SW_SIZE, size.as_mut_ptr().cast()),
            param(
                ffi::RENDER_PARAM_SW_FORMAT,
                c"rgb0".as_ptr().cast_mut().cast(),
            ),
            param(ffi::RENDER_PARAM_SW_STRIDE, (&raw mut stride).cast()),
            param(ffi::RENDER_PARAM_SW_POINTER, buf.as_mut_ptr().cast()),
            param(ffi::RENDER_PARAM_INVALID, ptr::null_mut()),
        ];
        // SAFETY: `buf` holds exactly `stride * height` writable bytes and all
        // parameters outlive the call.
        unsafe { ffi::mpv_render_context_render(self.ctx, params.as_mut_ptr()) >= 0 }
    }
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        // SAFETY: valid context, not used afterwards; stops further callbacks.
        unsafe { ffi::mpv_render_context_free(self.ctx) }
    }
}

pub(crate) fn param(kind: c_int, data: *mut c_void) -> ffi::mpv_render_param {
    ffi::mpv_render_param { kind, data }
}

/// Called by mpv from arbitrary threads; must not call into mpv.
unsafe extern "C" fn on_update(ctx: *mut c_void) {
    // SAFETY: `ctx` is the `Arc<Shared>` pointer kept alive by RenderContext.
    let shared = unsafe { &*ctx.cast::<Shared>() };
    shared.render.poke(|s| s.update = true);
}

/// mpv leaves the padding byte of "rgb0" at zero; make it opaque alpha.
fn set_opaque(pixels: &mut [u8]) {
    // SAFETY: any byte pattern is a valid u32; `align_to_mut` handles alignment.
    let (head, words, tail) = unsafe { pixels.align_to_mut::<u32>() };
    debug_assert!(
        head.is_empty() && tail.is_empty(),
        "render() checked alignment"
    );
    let alpha = u32::from_ne_bytes([0, 0, 0, 255]);
    for word in words {
        *word |= alpha;
    }
}

/// Largest size with the video's aspect that fits `max`, never upscaled.
pub(crate) fn fit(video: (u32, u32), max: (u32, u32)) -> Option<(u32, u32)> {
    if video.0 == 0 || video.1 == 0 || max.0 == 0 || max.1 == 0 {
        return None;
    }
    // Bound both the FBO dimensions and byte count even for an untrusted
    // display aspect ratio or an oversized host window. Allow DCI 8K in
    // landscape or portrait and apply the cap before fitting the aspect.
    let bounds = if video.0 >= video.1 {
        (8192, 4320)
    } else {
        (4320, 8192)
    };
    let max = (max.0.min(bounds.0), max.1.min(bounds.1));
    let scale = (f64::from(max.0) / f64::from(video.0))
        .min(f64::from(max.1) / f64::from(video.1))
        .min(1.0);
    let dim = |v: u32, m: u32| ((f64::from(v) * scale).round() as u32).clamp(1, m);
    Some((dim(video.0, max.0), dim(video.1, max.1)))
}

/// Render thread body: sleeps until mpv or the player asks for a frame.
pub(crate) fn run(mut ctx: RenderContext) {
    let shared = Arc::clone(&ctx.shared);
    let render = &shared.render;
    let mut spare = Vec::new();
    let mut serial = 0;
    loop {
        let (update, redraw, video, max, imports, target, mut pending, generation) = {
            let mut s = lock(&render.signal);
            while !(s.update || s.redraw || s.shutdown) {
                s = render.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
            if s.shutdown {
                break;
            }
            let taken = (
                s.update,
                s.redraw,
                s.video,
                s.max,
                s.import.take(),
                s.prepared.take(),
                s.requested.is_some(),
                render.generation.load(Ordering::SeqCst),
            );
            (s.update, s.redraw) = (false, false);
            taken
        };
        if let (Some(change), Some(gpu)) = (imports, &mut ctx.gpu) {
            gpu.reconfigure(change);
        }
        if let (Some(target), Some(gpu)) = (target, &mut ctx.gpu)
            && !gpu.change_target(target)
        {
            // The driver could not create a linear framebuffer. Revert mpv
            // before presenting to an eight-bit buffer. Preserve newer requests.
            let mut s = lock(&render.signal);
            if s.requested.is_none() && s.prepared.is_none() {
                s.requested = Some(Target(None));
            }
            drop(s);
            ctx.mpv.wakeup();
            pending = true;
        }
        let new_frame = update && ctx.update() & ffi::RENDER_UPDATE_FRAME != 0;
        // A partial set of mpv color changes must never reach the old
        // presentation format. Keep servicing mpv without waiting for it.
        if pending {
            if new_frame {
                crate::gpu::skip_frame(ctx.ctx);
            }
            continue;
        }
        let Some((width, height)) = video.and_then(|v| fit(v, max)) else {
            continue;
        };
        if !(new_frame || redraw) {
            continue;
        }
        if spare.capacity() == 0 {
            spare = std::mem::take(&mut *lock(&render.recycled));
        }
        // The presenter can see this ID even if the device is replaced
        // during submission. Never give it to a second frame.
        serial += 1;
        let renderer = if let Some(gpu) = &mut ctx.gpu {
            let Some(renderer) = gpu.draw(
                ctx.ctx,
                &shared,
                [width, height],
                serial,
                generation,
                &mut spare,
            ) else {
                continue;
            };
            renderer
        } else {
            spare.resize(width as usize * height as usize * 4, 0);
            if !ctx.render(width, height, &mut spare) {
                continue;
            }
            set_opaque(&mut spare);
            Renderer::Software
        };
        if !render.current(generation) {
            continue;
        }
        {
            let mut state = shared.state();
            state.renderer = renderer;
            state.rendered_frames += 1;
        }
        if renderer.shared() {
            // A previous readback can outlive a delayed window import.
            if let Some(old) = render.take().and_then(Arc::into_inner) {
                spare = old.pixels;
            }
            shared.notify();
            continue;
        }
        let pixels = std::mem::take(&mut spare);
        let frame = Arc::new(VideoFrame {
            width,
            height,
            serial,
            pixels,
        });
        let previous = {
            let mut slot = lock(&render.frame);
            if render.generation.load(Ordering::SeqCst) != generation {
                continue;
            }
            slot.replace(frame)
        };
        // Reuse the old buffer when the UI no longer holds the previous frame.
        if let Some(old) = previous.and_then(Arc::into_inner) {
            spare = old.pixels;
        }
        shared.notify();
    }
    drop(ctx);
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn a_late_color_change_does_not_replace_a_newer_request() {
        use super::{RenderShared, Target, lock};
        let render = RenderShared::new((320, 180));
        let hdr = Target(Some(417));
        let sdr = Target(None);
        render.request_target(hdr);
        render.request_target(sdr);
        render.target_ready(hdr, hdr);
        assert!(render.requested_target() == Some(sdr));
        assert!(lock(&render.signal).prepared.is_none());
        render.target_ready(sdr, sdr);
        assert!(lock(&render.signal).prepared == Some(sdr));
        render.request_target(hdr);
        assert!(lock(&render.signal).prepared.is_none());
    }

    #[test]
    fn fit_preserves_aspect_and_never_upscales() {
        assert_eq!(fit((1920, 1080), (960, 960)), Some((960, 540)));
        assert_eq!(fit((1920, 800), (1280, 720)), Some((1280, 533)));
        assert_eq!(fit((640, 360), (1920, 1080)), Some((640, 360)));
        assert_eq!(fit((360, 640), (1000, 320)), Some((180, 320)));
        assert_eq!(fit((0, 640), (100, 100)), None);
        assert_eq!(fit((100, 100), (0, 100)), None);
        let limit = (u32::MAX, u32::MAX);
        assert_eq!(fit(limit, limit), Some((4320, 4320)));
        assert_eq!(fit((16384, 8640), limit), Some((8192, 4320)));
        assert_eq!(fit((8640, 16384), limit), Some((4320, 8192)));
        assert_eq!(fit((1, u32::MAX), limit), Some((1, 8192)));
    }
}
