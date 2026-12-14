//! Import the texture mpv finished drawing into Rune's Vulkan device.
use rune::{
    ColorGamut, ColorInfo, NativeSurface,
    native_surface::Transfer,
    native_surface::linux::{self, Dmabuf, DmabufBuffer, DmabufPlane},
};
use rune_playback::VideoOutput;
use std::sync::Arc;

use crate::device::VideoMode;

#[cfg(test)]
mod test;

pub(super) fn output(
    mode: VideoMode,
    surface: &NativeSurface,
    display: &crate::display::Display,
) -> VideoOutput {
    if cfg!(test) || rune::is_headless() || mode == VideoMode::Software {
        return VideoOutput::Software;
    }
    if mode == VideoMode::Copy {
        return VideoOutput::OpenGl;
    }
    shared(mode, surface, display)
}

fn shared(
    mode: VideoMode,
    surface: &NativeSurface,
    display: &crate::display::Display,
) -> VideoOutput {
    let surface = surface.clone();
    let peak_nits = display.peak().filter(|_| mode == VideoMode::Auto);
    let window = display.clone();
    let display = display.clone();
    VideoOutput::Shared {
        peak_nits,
        target: Box::new(move || {
            if mode == VideoMode::Auto && window.peak().is_some() && !window.linear() {
                return None;
            }
            Some(rune_playback::ImportTarget {
                render_node: linux::import_target()?.render_node?.into(),
                formats: linux::import_formats(),
            })
        }),
        import: Box::new(move |image| {
            let plane = DmabufPlane {
                fd: image.fd,
                offset: image.offset,
                stride: image.stride,
                modifier: image.modifier,
            };
            let buffer = Arc::new(DmabufBuffer::new(plane, image.size, image.fourcc).ok()?);
            let surface = surface.clone();
            let hdr = image.fourcc == linux::DRM_FORMAT_ABGR16161616F;
            let display = display.clone();
            let generation = display.generation();
            Some(Box::new(move |id, release| {
                let mut frame = Dmabuf::new(buffer.clone());
                if hdr {
                    frame = frame.with_color(ColorInfo {
                        transfer: Transfer::Linear,
                        gamut: ColorGamut::Bt2020,
                        ..Default::default()
                    });
                }
                display.submit(generation, hdr, || {
                    surface.push_dmabuf(frame.on_read(release), id)
                })
            }))
        }),
    }
}
