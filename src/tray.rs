//! Some tiling Wayland compositors ignore the minimize request. Hide the
//! window only when a tray host confirms that users can get it back.
use rune::{AppHandle, CloseResponse, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec, Tx};

use crate::State;

pub(crate) struct DesktopTray {
    app: AppHandle<State>,
    enabled: bool,
    icon: Option<Tray>,
    hidden: bool,
}

fn tiling_wayland(desktop: &str) -> bool {
    desktop.split(':').any(|name| {
        ["Hyprland", "sway", "niri", "river"]
            .iter()
            .any(|wm| name.eq_ignore_ascii_case(wm))
    })
}

impl DesktopTray {
    pub(crate) fn attach(handle: AppHandle<State>) -> Option<Self> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none()
            || !tiling_wayland(&std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default())
        {
            return None;
        }
        Some(Self {
            app: handle,
            enabled: false,
            icon: None,
            hidden: false,
        })
    }

    fn create(&self) -> Option<Tray> {
        let pixels = image::load_from_memory(include_bytes!("../assets/images/stremio_symbol.png"))
            .ok()?
            .resize(64, 64, image::imageops::FilterType::Lanczos3)
            .into_rgba8();
        let icon = TrayIcon::rgba(pixels.width(), pixels.height(), pixels.into_raw());
        let spec = TraySpec::new("org.stremio.Rune", "Stremio Rune", icon)
            .tooltip("Stremio Rune")
            .menu(vec![
                TrayItem::action("open", "Open Stremio Rune"),
                TrayItem::Separator,
                TrayItem::action("quit", "Quit"),
            ]);
        let app = self.app.clone();
        Tray::new(spec, move |event| match event {
            TrayEvent::Activate { token: Some(token) } => app.activate(token),
            TrayEvent::Activate { token: None } => app.open(),
            TrayEvent::Menu(id) if id == "open" => app.open(),
            TrayEvent::Menu(id) if id == "quit" => app.quit(),
            TrayEvent::HostChanged(false) => app.update(|s, _| s.reveal_window()),
            _ => {}
        })
        .ok()
    }
}

impl State {
    pub(crate) fn reveal_window(&mut self) {
        if let Some(tray) = self.tray.as_mut()
            && std::mem::take(&mut tray.hidden)
        {
            tray.app.open();
        }
    }

    pub(crate) fn sync_tray(&mut self) {
        let Some(tray) = &mut self.tray else {
            return;
        };
        let enabled = !self.core.read().ctx.profile.settings.quit_on_close;
        if enabled != tray.enabled {
            tray.enabled = enabled;
            if enabled {
                tray.icon = tray.create();
            } else {
                tray.icon = None;
                self.reveal_window();
            }
        }
    }

    pub(crate) fn close_request(&mut self, tx: &mut Tx) -> CloseResponse {
        if self.core.read().ctx.profile.settings.quit_on_close {
            return CloseResponse::Close;
        }
        if let Some(tray) = &mut self.tray {
            if tray.icon.as_ref().and_then(Tray::host_shown) == Some(true) {
                tray.hidden = true;
                self.confirm_quit = false;
                tray.app.hide();
            } else {
                self.confirm_quit = true;
                tx.focus("cancel-quit", false);
                (self.wake)();
            }
        } else {
            tx.minimize();
        }
        CloseResponse::Defer
    }

    pub(crate) fn window_shown(&mut self) {
        if let Some(tray) = self.tray.as_mut() {
            tray.hidden = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_tray_fallback_for_non_minimizing_desktops() {
        assert!(tiling_wayland("Hyprland"));
        assert!(tiling_wayland("wlroots:SWAY"));
        for name in ["KDE", "GNOME:GNOME", "X11", ""] {
            assert!(!tiling_wayland(name));
        }
    }
}
