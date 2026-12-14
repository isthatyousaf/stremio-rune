use rune::{Align, Color, El, ScrollSpec, TextStyle, col, row, text_input};
use rune_cast::Device;
use std::net::{IpAddr, SocketAddr};

use super::{Choice, Ui, button};
use crate::{
    State,
    casting::{Control, Panel, Remote},
    playback::Playing,
};

fn receiver(address: &str) -> Option<Device> {
    let text = address.trim();
    let addr = text.parse::<SocketAddr>().ok().or_else(|| {
        text.parse::<IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, 8009))
    })?;
    if addr.port() == 0 || addr.ip().is_multicast() || addr.ip().is_unspecified() {
        return None;
    }
    Some(Device {
        id: addr.to_string(),
        name: addr.to_string(),
        model: None,
        addresses: vec![addr.ip()],
        port: addr.port(),
        capabilities: None,
    })
}

impl State {
    fn receiver_address(&mut self) {
        if let Some(p) = self.playing.as_mut() {
            p.cast.panel = match receiver(&p.cast.address.text) {
                Some(device) => Panel::Confirm(device),
                None => Panel::Error("Enter an IP address, optionally followed by a port."),
            };
        }
    }
}

impl Ui<'_> {
    pub(super) fn cast_panel(&self, p: &Playing) -> El {
        let u = self.u;
        let mut body = col()
            .w_full()
            .gap(u)
            .shrink()
            .min_h(0.)
            .scroll(ScrollSpec::default());
        let mut actions = row().w_full().gap(u).justify_end();
        match &p.cast.panel {
            Panel::Closed => return rune::el(),
            Panel::Finding => body = body.child(self.label("Looking for devices…", 1., 500.)),
            Panel::Connecting(name) => {
                body = body.child(self.txt(format!("Connecting to {name}…"), 1., 500.).wrap())
            }
            Panel::Devices(_) | Panel::Error(_) => {
                match &p.cast.panel {
                    Panel::Error(message) => {
                        body = body.child(self.txt(message, 1., 500.).color(self.c.danger).wrap())
                    }
                    Panel::Devices(devices) if devices.is_empty() => {
                        body = body.child(
                            self.label("No Cast receivers found on this network.", 1., 500.)
                                .wrap(),
                        )
                    }
                    Panel::Devices(devices) => {
                        for (i, device) in devices.iter().enumerate() {
                            let receiver = device.clone();
                            let description = device.model.as_deref().unwrap_or("Google Cast");
                            body = body.child(
                                button(&device.name)
                                    .key(format!("cast-device-{i}"))
                                    .w_full()
                                    .h(4.2 * u)
                                    .px(u)
                                    .radius(0.7 * u)
                                    .fill(self.c.surface)
                                    .hover(self.c.hover)
                                    .gap(u)
                                    .child(self.icon("device-tv", 1.9, self.c.muted))
                                    .child(
                                        col()
                                            .grow(1.)
                                            .min_w(0.)
                                            .child(self.txt(&device.name, 1.1, 500.).truncate())
                                            .child(
                                                self.txt(description, 0.88, 400.)
                                                    .color(self.c.muted)
                                                    .truncate(),
                                            ),
                                    )
                                    .on_press(move |s: &mut State| {
                                        if let Some(p) = &mut s.playing {
                                            p.cast.panel = Panel::Confirm(receiver.clone());
                                        }
                                    }),
                            );
                        }
                    }
                    _ => {}
                }
                body = body.child(
                    row()
                        .w_full()
                        .gap(u)
                        .center_y()
                        .child(
                            text_input(&p.cast.address, TextStyle::new(u, 400.))
                                .single_line()
                                .key("cast-address")
                                .label("Receiver IP address")
                                .placeholder(self.tr("Receiver IP address"), self.c.muted)
                                .color(self.c.fg)
                                .h(3.2 * u)
                                .align_y(Align::Center)
                                .px(1.4 * u)
                                .radius(2. * u)
                                .fill(self.c.surface)
                                .grow(1.)
                                .min_w(0.)
                                .on_edit(|s: &mut State| {
                                    &mut s.playing.as_mut().expect("active player").cast.address
                                })
                                .on_submit(|s: &mut State, _| s.receiver_address()),
                        )
                        .child(
                            self.pill("Connect")
                                .key("cast-connect")
                                .on_press(State::receiver_address),
                        ),
                );
                actions = actions.child(
                    self.pill("Search again")
                        .key("cast-scan")
                        .on_press(State::cast_menu),
                );
            }
            Panel::Confirm(device) => {
                let ip = device
                    .addresses
                    .first()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                body=body.child(self.txt(&device.name,1.25,600.).wrap())
                    .child(self.txt(ip,0.95,400.).color(self.c.muted))
                    .child(self.label(if p.relay_required(){
                        "Rune will share this video over your local network with this receiver until casting stops."
                    }else{
                        "The receiver will get the video URL. It may contain a private access token."
                    },1.,500.).wrap().w_full())
                    .child(self.label("The receiver may also get WebVTT subtitle links. Rune cannot verify the receiver’s identity. Only cast to a device you trust.",0.95,400.).color(self.c.muted).wrap().w_full());
                actions = actions.child(
                    self.pill("Start casting")
                        .key("cast-start")
                        .fill(self.c.accent)
                        .on_press(State::cast_start),
                );
            }
        }
        body = body.key(match p.cast.panel {
            Panel::Closed => "closed",
            Panel::Finding => "scan",
            Panel::Devices(_) => "devices",
            Panel::Error(_) => "error",
            Panel::Confirm(_) => "confirm",
            Panel::Connecting(_) => "connect",
        });
        let panel = col()
            .key("cast-dialog")
            .w(34. * u)
            .max_h(self.h - 4. * u)
            .gap(1.5 * u)
            .padding(2. * u)
            .radius(1.2 * u)
            .fill(self.c.popup)
            .directional_focus()
            .modal(true, State::cast_cancel)
            .child(
                row()
                    .w_full()
                    .gap(u)
                    .center_y()
                    .child(self.icon("cast", 1.8, self.c.fg))
                    .child(self.label("Cast to device", 1.45, 600.).grow(1.))
                    .child(
                        self.icon_button("close", "Close")
                            .key("cast-close")
                            .on_press(State::cast_cancel),
                    ),
            )
            .child(body)
            .child(actions);
        col()
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .fill(Color::srgb(0).alpha(0.66))
            .child(panel)
    }

    pub(super) fn remote_controls(&self, remote: &Remote) -> El {
        let mut controls = row().gap(self.u * 0.5).center_y();
        if !remote.subtitles.is_empty() {
            let active = remote.subtitle();
            let option = |label: String, index: Option<usize>| {
                Choice::new(label, move |s| {
                    if let Some(receiver) = s.playing.as_ref().and_then(|p| p.cast.remote.as_ref())
                    {
                        receiver.send(Control::Subtitle(index));
                    }
                })
                .checked(active == index)
            };
            let mut choices = vec![option("Off".into(), None)];
            for (i, sub) in remote.subtitles.iter().enumerate() {
                let name = sub
                    .name
                    .clone()
                    .or_else(|| sub.language.clone())
                    .unwrap_or_else(|| format!("Subtitle {}", i + 1));
                choices.push(option(name, Some(i)));
            }
            controls = controls.child(
                self.control("subtitles", "Subtitles", "remote-subtitles")
                    .on_press(move |s: &mut State| s.choices("remote-subtitles", choices.clone())),
            );
        }
        controls.child(
            self.control("cast-connected", "Stop casting", "cast")
                .on_press(State::cast_menu),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::receiver;

    #[test]
    fn explicit_receiver_accepts_addresses_without_resolving_names() {
        assert_eq!(receiver("192.168.2.3").unwrap().port, 8009);
        assert_eq!(receiver("[::1]:9000").unwrap().port, 9000);
        for addr in [
            "https://example.com",
            "0.0.0.0",
            "224.0.0.251",
            "192.168.1.23:0",
            "host.invalid",
        ] {
            assert!(receiver(addr).is_none());
        }
    }
}
