//! DNS-SD publication for explicitly configured remote listeners.
use std::net::SocketAddr;

use mdns_sd::{IfKind, ServiceDaemon, ServiceInfo};
use serde::Deserialize;

use crate::DaemonError;

const SERVICE_TYPE: &str = "_wakefold._tcp.local.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    name: String,
    hostname: String,
}

impl Config {
    pub(crate) fn advertise(&self, address: SocketAddr) -> Result<Advertisement, DaemonError> {
        if address.ip().is_loopback() {
            return Err("advertising requires a LAN listener".into());
        }
        let hostname = self.hostname.trim_end_matches('.');
        let label = hostname
            .strip_suffix(".local")
            .ok_or("discovery hostname must end in .local")?;
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("discovery hostname must be a single DNS label followed by .local".into());
        }
        let name = self.name.trim();
        if name.is_empty() || name.len() > 63 || name.chars().any(char::is_control) {
            return Err("discovery name must contain 1–63 bytes of display text".into());
        }

        let ip = address.ip();
        let ips = if ip.is_unspecified() {
            vec![]
        } else {
            vec![ip]
        };
        let mut info = ServiceInfo::new(
            SERVICE_TYPE,
            name,
            &format!("{hostname}."),
            &ips[..],
            address.port(),
            &[("version", "1")][..],
        )?;
        if ip.is_unspecified() {
            info = info.enable_addr_auto();
        }

        let daemon = ServiceDaemon::new()?;
        let advertisement = Advertisement { daemon };
        let daemon = &advertisement.daemon;
        daemon.disable_interface(IfKind::LoopbackV4)?;
        daemon.disable_interface(IfKind::LoopbackV6)?;
        if ip.is_ipv4() {
            daemon.disable_interface(IfKind::IPv6)?;
        } else {
            daemon.disable_interface(IfKind::IPv4)?;
        }
        daemon.register(info)?;
        tracing::info!(
            hostname,
            port = address.port(),
            "advertising Wakefold over mDNS"
        );
        Ok(advertisement)
    }
}

pub(crate) struct Advertisement {
    daemon: ServiceDaemon,
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        // Shutdown withdraws the published service and stops the background daemon.
        let _ = self.daemon.shutdown();
    }
}
