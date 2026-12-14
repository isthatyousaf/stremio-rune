//! Probe the desktop's active color mode, independently of the panel's EDID.
//! Rune presents one surface which can move between outputs. Use HDR only
//! when all of them support it, at the lowest peak reported by those outputs.
use rune::compose::{Compositor, Frame};
use std::sync::{Arc, Mutex, MutexGuard};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1 as output, wp_color_manager_v1 as manager,
    wp_image_description_info_v1 as info, wp_image_description_v1 as description,
};

#[derive(Clone, Default)]
pub(crate) struct Display {
    peak: Option<u16>,
    window: Arc<Mutex<Window>>,
}

#[derive(Default)]
struct Window {
    device: Option<rune::compose::DeviceKey>,
    generation: u64,
    linear: bool,
    released: bool,
}

impl Display {
    pub(crate) fn detect() -> Self {
        // A pre-opened WAYLAND_SOCKET is reserved for the window itself.
        if rune::is_headless()
            || std::env::var_os("WAYLAND_DISPLAY").is_none()
            || std::env::var_os("WAYLAND_SOCKET").is_some()
        {
            return Self::default();
        }
        Self {
            peak: Probe::read(),
            ..Self::default()
        }
    }

    pub(crate) fn peak(&self) -> Option<u16> {
        self.peak
    }

    #[cfg(test)]
    pub(crate) fn simulated(peak: u16) -> Self {
        Self {
            peak: Some(peak),
            window: Arc::new(Mutex::new(Window {
                linear: true,
                ..Window::default()
            })),
        }
    }

    pub(crate) fn begin_frame(
        &mut self,
        device: rune::compose::DeviceKey,
        wide: bool,
        video: Option<(&rune_playback::Player, &rune::NativeSurface)>,
    ) {
        let mut window = self.window();
        let replaced = window
            .device
            .replace(device)
            .is_some_and(|old| old != device);
        if !replaced && window.linear == wide && !window.released {
            return;
        }
        window.generation += 1;
        window.linear = wide;
        window.released = false;
        if let Some((player, surface)) = video {
            // A previous device may still hold the old direct import. Rune
            // can't notify the producer of a failed read in that case.
            surface.clear();
            player.refresh_output();
        }
    }

    fn window(&self) -> MutexGuard<'_, Window> {
        self.window.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn linear(&self) -> bool {
        let window = self.window();
        window.linear && !window.released
    }

    pub(crate) fn generation(&self) -> u64 {
        self.window().generation
    }

    /// Serialize only the final surface update with begin_frame's clear.
    /// GL rendering and Vulkan import never run under the window lock.
    pub(crate) fn submit(
        &self,
        generation: u64,
        hdr: bool,
        push: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let window = self.window();
        if window.released || generation != window.generation || (hdr && !window.linear) {
            return Err("The video output changed".into());
        }
        push()
    }
}

// A color-managed desktop alone is insufficient. Confirm that Rune actually
// acquired an extended linear swapchain before accepting the first HDR frame.
impl Compositor<crate::State> for Display {
    fn render(&mut self, f: &mut Frame<'_, crate::State>) {
        let wide = f.format == rune::wgpu::TextureFormat::Rgba16Float && !f.srgb_blend();
        let video = f.rt.state.playing.as_ref().map(|p| (&p.player, &p.surface));
        self.begin_frame(f.device_key(), wide, video);
        f.draw_ui();
    }

    fn draws_own(&self) -> bool {
        false
    }

    fn release_gpu(&mut self) {
        self.window().released = true;
    }
}

#[derive(Clone, Copy, Default)]
struct Output {
    hdr: bool,
    complete: bool,
    max: Option<u32>,
    target: Option<u32>,
}

impl Output {
    fn peak(self) -> Option<u16> {
        let nits = self.target.or(self.max)?;
        (self.hdr && self.complete && (204..=10_000).contains(&nits)).then_some(nits as u16)
    }
}

struct Probe(Vec<Output>);

impl Probe {
    fn read() -> Option<u16> {
        let conn = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<Self>(&conn).ok()?;
        let qh = queue.handle();
        let manager: manager::WpColorManagerV1 = globals.bind(&qh, 1..=1, ()).ok()?;
        let outputs = globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| g.name)
                .collect::<Vec<_>>()
        });
        let mut probe = Self(vec![Output::default(); outputs.len()]);
        for (id, name) in outputs.into_iter().enumerate() {
            let wl: wl_output::WlOutput = globals.registry().bind(name, 1, &qh, ());
            manager
                .get_output(&wl, &qh, ())
                .get_image_description(&qh, id);
        }
        // The ready event requests the description's actual data. One more
        // roundtrip delivers the data. Treat missing or delayed data as SDR.
        queue.roundtrip(&mut probe).ok()?;
        queue.roundtrip(&mut probe).ok()?;
        probe.peak()
    }

    fn peak(&self) -> Option<u16> {
        let mut lowest = None;
        for output in &self.0 {
            let peak = output.peak()?;
            lowest = Some(lowest.map_or(peak, |other: u16| other.min(peak)));
        }
        lowest
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Probe: ignore wl_output::WlOutput);
delegate_noop!(Probe: ignore manager::WpColorManagerV1);
delegate_noop!(Probe: ignore output::WpColorManagementOutputV1);

impl Dispatch<description::WpImageDescriptionV1, usize> for Probe {
    fn event(
        _: &mut Self,
        proxy: &description::WpImageDescriptionV1,
        event: description::Event,
        id: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if matches!(event, description::Event::Ready { .. }) {
            proxy.get_information(qh, *id);
        }
    }
}

impl Dispatch<info::WpImageDescriptionInfoV1, usize> for Probe {
    fn event(
        state: &mut Self,
        _: &info::WpImageDescriptionInfoV1,
        event: info::Event,
        id: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use manager::TransferFunction::{Hlg, St2084Pq};
        let output = &mut state.0[*id];
        match event {
            info::Event::TfNamed { tf } => output.hdr = matches!(tf, WEnum::Value(St2084Pq | Hlg)),
            info::Event::TargetLuminance { max_lum, .. } => output.target = Some(max_lum),
            info::Event::Luminances { max_lum, .. } => output.max = Some(max_lum),
            info::Event::Done => output.complete = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_known_hdr_on_every_display() {
        let hdr = Output {
            hdr: true,
            complete: true,
            max: Some(1000),
            target: Some(420),
        };
        let bright = Output {
            target: None,
            ..hdr
        };
        assert_eq!(Probe(vec![]).peak(), None);
        assert_eq!(Probe(vec![bright]).peak(), Some(1000));
        assert_eq!(Probe(vec![bright, hdr]).peak(), Some(420));
        for other in [
            Output { hdr: false, ..hdr },
            Output {
                complete: false,
                ..hdr
            },
            Output {
                target: Some(203),
                ..hdr
            },
            Output {
                target: Some(10001),
                ..hdr
            },
            Output::default(),
        ] {
            assert_eq!(Probe(vec![hdr, other]).peak(), None);
        }
    }
}
