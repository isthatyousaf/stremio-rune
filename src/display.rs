//! Probe the desktop's active color mode, independently of the panel's EDID.
//! Rune presents one surface which can move between outputs. Use HDR only
//! when all of them support it, at the lowest peak reported by those outputs.
use rune::compose::{Compositor, Frame};
use std::{
    os::fd::AsFd,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::{io::Interest, net::UnixStream, sync::watch};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1 as output, wp_color_manager_v1 as manager,
    wp_image_description_info_v1 as info, wp_image_description_v1 as description,
};

#[derive(Clone, Default)]
pub(crate) struct Display {
    updates: Option<watch::Receiver<Option<u16>>>,
    window: Arc<Mutex<Window>>,
}

#[derive(Default)]
struct Window {
    peak: Option<u16>,
    device: Option<rune::compose::DeviceKey>,
    generation: u64,
    linear: bool,
    released: bool,
}

impl Display {
    pub(crate) fn detect(wake: rune::Waker) -> Self {
        // A pre-opened WAYLAND_SOCKET is reserved for the window itself.
        if rune::is_headless()
            || std::env::var_os("WAYLAND_DISPLAY").is_none()
            || std::env::var_os("WAYLAND_SOCKET").is_some()
        {
            return Self::default();
        }
        let Some((probe, queue)) = Probe::read() else {
            return Self::default();
        };
        let peak = probe.peak();
        if !probe.scrgb && peak.is_none() {
            return Self::default();
        }
        let (tx, updates) = watch::channel(peak);
        crate::engine::IO.spawn(probe.watch(queue, tx, wake));
        Self {
            updates: Some(updates),
            window: Arc::new(Mutex::new(Window {
                peak,
                ..Window::default()
            })),
        }
    }

    // Rune chooses its presentation format when the window is created.
    // Reserve a linear surface on capable desktops even if HDR starts off.
    pub(crate) fn wide_color(&self) -> bool {
        self.updates.is_some()
    }

    pub(crate) fn peak(&self) -> Option<u16> {
        self.window().peak
    }

    pub(crate) fn poll(&mut self, player: Option<&rune_playback::Player>) -> bool {
        let Some(updates) = &mut self.updates else {
            return false;
        };
        let peak = match updates.has_changed() {
            Ok(false) => return false,
            Ok(true) => *updates.borrow_and_update(),
            Err(_) => {
                self.updates = None;
                None
            }
        };
        let mut window = self.window();
        if window.peak == peak {
            return false;
        }
        window.peak = peak;
        drop(window);
        if let Some(player) = player {
            player.set_hdr_peak(peak);
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn simulated(peak: u16) -> Self {
        Self {
            updates: None,
            window: Arc::new(Mutex::new(Window {
                peak: Some(peak),
                linear: true,
                ..Window::default()
            })),
        }
    }

    #[cfg(test)]
    pub(crate) fn simulated_changes() -> (Self, watch::Sender<Option<u16>>) {
        let (tx, updates) = watch::channel(None);
        (
            Self {
                updates: Some(updates),
                ..Self::default()
            },
            tx,
        )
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

#[derive(Default)]
struct Probe {
    outputs: Vec<Output>,
    names: Vec<u32>,
    scrgb: bool,
    changed: bool,
}

impl Probe {
    fn read() -> Option<(Self, EventQueue<Self>)> {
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
        let mut probe = Self {
            outputs: vec![Output::default(); outputs.len()],
            names: outputs,
            ..Default::default()
        };
        for (id, &name) in probe.names.iter().enumerate() {
            let wl: wl_output::WlOutput = globals.registry().bind(name, 1, &qh, ());
            manager
                .get_output(&wl, &qh, ())
                .get_image_description(&qh, id);
        }
        // The ready event requests the description's actual data. One more
        // roundtrip delivers the data. Treat missing or delayed data as SDR.
        queue.roundtrip(&mut probe).ok()?;
        queue.roundtrip(&mut probe).ok()?;
        Some((probe, queue))
    }

    // Image descriptions are immutable. Rebuild the snapshot on a color
    // or connector change, including all displays that joined or left.
    async fn watch(
        mut self,
        mut queue: EventQueue<Self>,
        tx: watch::Sender<Option<u16>>,
        wake: rune::Waker,
    ) {
        loop {
            tokio::select! {
                _ = tx.closed() => return,
                result = self.changed(&mut queue) => if result.is_none() { break },
            }
            let Ok(Some((next, events))) = tokio::task::spawn_blocking(Self::read).await else {
                break;
            };
            self = next;
            queue = events;
            let peak = self.peak();
            if *tx.borrow() != peak {
                tx.send_replace(peak);
                wake();
            }
        }
        drop(tx);
        wake();
    }

    async fn changed(&mut self, queue: &mut EventQueue<Self>) -> Option<()> {
        // Use Tokio for readiness only. The Wayland queue owns all reads
        // from its Unix socket, including descriptor passing.
        let socket = std::os::unix::net::UnixStream::from(queue.as_fd().try_clone_to_owned().ok()?);
        socket.set_nonblocking(true).ok()?;
        let socket = UnixStream::from_std(socket).ok()?;
        loop {
            queue.dispatch_pending(self).ok()?;
            if self.changed {
                return Some(());
            }
            socket.readable().await.ok()?;
            let Some(read) = queue.prepare_read() else {
                continue;
            };
            let result = socket.try_io(Interest::READABLE, || {
                read.read().map_err(|err| match err {
                    wayland_client::backend::WaylandError::Io(e) => e,
                    other => std::io::Error::other(other),
                })
            });
            if let Err(err) = result
                && err.kind() != std::io::ErrorKind::WouldBlock
            {
                return None;
            }
        }
    }

    fn peak(&self) -> Option<u16> {
        let mut lowest = None;
        for output in &self.outputs {
            let peak = output.peak()?;
            lowest = Some(lowest.map_or(peak, |other: u16| other.min(peak)));
        }
        lowest
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.changed |= match event {
            wl_registry::Event::Global { interface, .. } => interface == "wl_output",
            wl_registry::Event::GlobalRemove { name } => state.names.contains(&name),
            _ => false,
        };
    }
}
delegate_noop!(Probe: ignore wl_output::WlOutput);
impl Dispatch<manager::WpColorManagerV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &manager::WpColorManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let manager::Event::SupportedFeature {
            feature: WEnum::Value(manager::Feature::WindowsScrgb),
        } = event
        {
            state.scrgb = true;
        }
    }
}
impl Dispatch<output::WpColorManagementOutputV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &output::WpColorManagementOutputV1,
        event: output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.changed |= matches!(event, output::Event::ImageDescriptionChanged);
    }
}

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
        let output = &mut state.outputs[*id];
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
    #[ignore = "requires a Wayland session with HDR enabled on all displays"]
    fn active_wayland_hdr() {
        let peak = Probe::read()
            .and_then(|(probe, _)| probe.peak())
            .expect("Wayland did not report an active HDR output");
        eprintln!("Wayland HDR peak: {peak} nits");
    }

    #[test]
    fn track_desktop_changes_between_videos() {
        let (mut app, desktop) = Display::simulated_changes();
        let compositor = app.clone();
        assert!(app.wide_color());
        assert_eq!(compositor.peak(), None);
        desktop.send(Some(417)).unwrap();
        assert!(app.poll(None));
        assert_eq!(compositor.peak(), Some(417));
        desktop.send(None).unwrap();
        desktop.send(Some(600)).unwrap();
        assert!(app.poll(None));
        assert_eq!(compositor.peak(), Some(600));
        assert!(!app.poll(None));
        drop(desktop);
        assert!(app.poll(None));
        assert_eq!(compositor.peak(), None);
    }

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
        let peak = |outputs| {
            Probe {
                outputs,
                ..Probe::default()
            }
            .peak()
        };
        assert_eq!(peak(vec![]), None);
        assert_eq!(peak(vec![bright]), Some(1000));
        assert_eq!(peak(vec![bright, hdr]), Some(420));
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
            assert_eq!(peak(vec![hdr, other]), None);
        }
    }
}
