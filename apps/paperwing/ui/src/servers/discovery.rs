//! Resolve nearby Wakefold daemons into the existing HTTPS connection form.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use anyhow::Result;
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent, instance_name_unescaped};
use tokio::time::{Instant, timeout_at};

use crate::profiles::Profile;

const SERVICE_TYPE: &str = "_wakefold._tcp.local.";

pub(super) async fn nearby() -> Result<Vec<Profile>> {
    let daemon = ServiceDaemon::new()?;
    let result = browse(&daemon).await;
    let _ = daemon.shutdown();
    result
}

async fn browse(daemon: &ServiceDaemon) -> Result<Vec<Profile>> {
    let events = daemon.browse(SERVICE_TYPE)?;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut services = BTreeMap::new();
    while let Ok(event) = timeout_at(deadline, events.recv_async()).await {
        match event? {
            ServiceEvent::ServiceResolved(service) => {
                if let Some(profile) = profile(&service) {
                    services.insert(service.get_fullname().to_ascii_lowercase(), profile);
                }
            }
            ServiceEvent::ServiceRemoved(_, name) => {
                services.remove(&name.to_ascii_lowercase());
            }
            ServiceEvent::SearchStopped(_) => break,
            _ => {}
        }
    }
    let mut addresses = BTreeSet::new();
    Ok(services
        .into_values()
        .filter(|profile| addresses.insert(profile.url.clone()))
        .collect())
}

fn profile(service: &ResolvedService) -> Option<Profile> {
    if service.get_property_val_str("version") != Some("1") || service.get_port() == 0 {
        return None;
    }
    let hostname = service
        .get_hostname()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let label = hostname.strip_suffix(".local")?;
    if label.is_empty()
        || label.len() > 63
        || label.starts_with('-')
        || label.ends_with('-')
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let name = instance_name_unescaped(service.get_fullname());
    if name.is_empty() || name.len() > 63 || name.chars().any(char::is_control) {
        return None;
    }
    Profile::remote(&name, &format!("https://{hostname}:{}", service.get_port())).ok()
}
