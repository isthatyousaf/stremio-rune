//! Cast device discovery through mDNS / DNS-SD (`_googlecast._tcp.local.`).

use crate::{Error, Result};
use mdns_sd::{Receiver, ServiceDaemon, ServiceEvent};
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;

const SERVICE: &str = "_googlecast._tcp.local.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Stable device id (TXT `id`), falling back to the mDNS instance name.
    pub id: String,
    /// User-visible name (TXT `fn`).
    pub name: String,
    /// Model name (TXT `md`), e.g. "Chromecast".
    pub model: Option<String>,
    /// IPv4 addresses first; tried in order when connecting.
    pub addresses: Vec<IpAddr>,
    pub port: u16,
    /// Capability bit mask (TXT `ca`) when advertised.
    pub capabilities: Option<u32>,
}

impl Device {
    /// True unless the device advertises that it has no video output (speakers).
    pub fn supports_video(&self) -> bool {
        self.capabilities.is_none_or(|ca| ca & 0x01 != 0)
    }

    /// True for speaker groups.
    pub fn is_group(&self) -> bool {
        self.capabilities.is_some_and(|ca| ca & 0x20 != 0)
    }

    pub(crate) fn from_service(
        fullname: &str,
        port: u16,
        addresses: impl IntoIterator<Item = IpAddr>,
        txt: impl Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        let instance = fullname
            .strip_suffix(SERVICE)?
            .trim_end_matches('.')
            .replace("\\.", ".");
        let mut addresses: Vec<IpAddr> = addresses.into_iter().collect();
        addresses.sort_by_key(|ip| (ip.is_ipv6(), *ip));
        addresses.dedup();
        if addresses.is_empty() || port == 0 {
            return None;
        }
        let non_empty = |key| txt(key).filter(|v| !v.is_empty());
        Some(Self {
            id: non_empty("id").unwrap_or_else(|| instance.clone()),
            name: non_empty("fn").unwrap_or(instance),
            model: non_empty("md"),
            addresses,
            port,
            capabilities: txt("ca").and_then(|ca| ca.parse().ok()),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoveryEvent {
    /// A device appeared or its details (name, addresses) changed.
    Found(Device),
    /// A device with this id stopped advertising.
    Lost(String),
}

/// A running mDNS browse. It stops when dropped.
///
/// Only start it on user request: it sends multicast queries on every interface.
pub struct Discovery {
    daemon: ServiceDaemon,
    events: Receiver<ServiceEvent>,
    /// mDNS full name to device id, for mapping removals.
    known: HashMap<String, String>,
}

impl Discovery {
    pub fn start() -> Result<Self> {
        let err = |e: mdns_sd::Error| Error::Discovery(e.to_string());
        let daemon = ServiceDaemon::new().map_err(err)?;
        let events = daemon.browse(SERVICE).map_err(err)?;
        Ok(Self {
            daemon,
            events,
            known: HashMap::new(),
        })
    }

    /// Waits for the next device change. Returns `None` if the browser stopped.
    pub async fn next(&mut self) -> Option<DiscoveryEvent> {
        loop {
            let event = self.events.recv_async().await.ok()?;
            if let Some(event) = self.translate(event) {
                return Some(event);
            }
        }
    }

    /// Blocking variant of [`Discovery::next`] for a GUI worker thread.
    pub fn blocking_next(&mut self) -> Option<DiscoveryEvent> {
        loop {
            let event = self.events.recv().ok()?;
            if let Some(event) = self.translate(event) {
                return Some(event);
            }
        }
    }

    fn translate(&mut self, event: ServiceEvent) -> Option<DiscoveryEvent> {
        match event {
            ServiceEvent::ServiceResolved(info) => {
                let device = Device::from_service(
                    &info.fullname,
                    info.port,
                    info.addresses.iter().map(|a| a.to_ip_addr()),
                    |key| info.get_property_val_str(key).map(String::from),
                )?;
                self.known.insert(info.fullname.clone(), device.id.clone());
                Some(DiscoveryEvent::Found(device))
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                self.known.remove(&fullname).map(DiscoveryEvent::Lost)
            }
            _ => None,
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

/// Browses for `timeout` and returns the devices still advertised, sorted by name.
pub async fn discover(timeout: Duration) -> Result<Vec<Device>> {
    let mut discovery = Discovery::start()?;
    let mut devices = HashMap::new();
    let _ = tokio::time::timeout(timeout, async {
        while let Some(event) = discovery.next().await {
            match event {
                DiscoveryEvent::Found(d) => devices.insert(d.id.clone(), d),
                DiscoveryEvent::Lost(id) => devices.remove(&id),
            };
        }
    })
    .await;
    let mut devices: Vec<Device> = devices.into_values().collect();
    devices.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    Ok(devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn txt<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn parses_cast_txt_records() {
        let addrs = ["fe80::1".parse().unwrap(), "192.168.1.20".parse().unwrap()];
        let txt = txt(&[
            ("id", "abc123"),
            ("fn", "Living Room TV"),
            ("md", "Chromecast"),
            ("ca", "201221"),
        ]);
        let d = Device::from_service("Chromecast-abc._googlecast._tcp.local.", 8009, addrs, txt)
            .unwrap();
        assert_eq!(d.id, "abc123");
        assert_eq!(d.name, "Living Room TV");
        assert_eq!(d.model.as_deref(), Some("Chromecast"));
        assert_eq!(d.addresses, [addrs[1], addrs[0]]);
        assert!(d.supports_video() && !d.is_group());
    }

    #[test]
    fn falls_back_to_instance_name_and_flags_audio_groups() {
        let addrs = ["10.0.0.5".parse().unwrap()];
        let d = Device::from_service(
            r"Kitchen\.Group._googlecast._tcp.local.",
            32187,
            addrs,
            txt(&[("ca", "2084"), ("fn", "")]),
        )
        .unwrap();
        assert_eq!(
            (d.id.as_str(), d.name.as_str()),
            ("Kitchen.Group", "Kitchen.Group")
        );
        assert!(!d.supports_video() && d.is_group());
    }

    #[test]
    fn ignores_unusable_records() {
        let none = txt(&[]);
        assert!(Device::from_service("x._googlecast._tcp.local.", 8009, [], &none).is_none());
        assert!(
            Device::from_service(
                "x._other._tcp.local.",
                8009,
                ["10.0.0.1".parse().unwrap()],
                &none
            )
            .is_none()
        );
    }
}
