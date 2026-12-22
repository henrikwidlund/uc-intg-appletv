// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Find Apple TV devices and AirPlay outputs on the network.

use crate::config_store::{DeviceConfig, clean_text, usable_id};
use crate::errors::network_down;
use crate::logging::RemoteText;
use log::{debug, info};
use ratv::discovery::{Address, Device, MDNS_PORT, ScanOptions, ServiceKind, scan, scan_until};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

/// Time for a multicast scan.
const SCAN_TIMEOUT: Duration = Duration::from_secs(3);
/// Time for a unicast scan to the last known address of a configured device.
const UNICAST_TIMEOUT: Duration = Duration::from_secs(2);

/// Scan for Apple TV devices. With an address, that host is asked first.
///
/// If the host does not answer, a multicast scan is used and only devices with that address
/// are kept. Some networks forward mDNS multicast between VLANs but block unicast UDP.
pub async fn scan_apple_tvs(address: Option<IpAddr>) -> Result<Vec<Device>, ratv::Error> {
    let mut options = ScanOptions::default();
    options.timeout = SCAN_TIMEOUT;
    let Some(ip) = address else {
        let mut devices = scan(&options).await?;
        devices.retain(Device::is_apple_tv);
        return Ok(devices);
    };

    let mut unicast = options.clone();
    unicast.targets = vec![SocketAddr::new(ip, MDNS_PORT)];
    let mut devices = scan_address(&unicast, ip).await?;
    if devices.is_empty() {
        info!("no answer from {ip}, scanning the network");
        let has_ip = |d: &Device| d.addresses.iter().any(|a| a.ip == ip);
        devices = scan_until(&options, |d| has_ip(d) && has_endpoints(d)).await?;
        devices.retain(has_ip);
    }
    devices.retain(Device::is_apple_tv);
    Ok(devices)
}

/// Ask one address. An error that is not [`network_down`] gives an empty list, so the caller
/// scans the network. The scan socket cannot send to some addresses, for example IPv6.
async fn scan_address(options: &ScanOptions, ip: IpAddr) -> Result<Vec<Device>, ratv::Error> {
    match scan(options).await {
        Err(e) if !network_down(&e) => {
            debug!("scan of {ip} failed: {e}");
            Ok(Vec::new())
        }
        r => r,
    }
}

/// Find a configured Apple TV.
///
/// Asks the last known address first. If the device does not answer there, scans the whole
/// network.
pub async fn find(cfg: &DeviceConfig) -> Result<Option<Device>, ratv::Error> {
    if let Some(ip) = cfg.address {
        let mut options = ScanOptions::default();
        options.timeout = UNICAST_TIMEOUT;
        options.targets = vec![SocketAddr::new(ip, MDNS_PORT)];
        if let Some(device) = scan_address(&options, ip)
            .await?
            .into_iter()
            .find(|d| cfg.matches_any(d.identifiers()))
        {
            debug!("[{}] found at {ip}", cfg.name);
            return Ok(Some(device));
        }
        info!("[{}] not found at {ip}, scanning the network", cfg.name);
    }

    let mut options = ScanOptions::default();
    options.timeout = SCAN_TIMEOUT;
    let found = |d: &Device| cfg.matches_any(d.identifiers());
    Ok(scan_until(&options, |d| found(d) && has_endpoints(d))
        .await?
        .into_iter()
        .find(found))
}

/// Returns `true` if the Companion and AirPlay services have answered. The connect uses both.
fn has_endpoints(device: &Device) -> bool {
    device.service(ServiceKind::Companion).is_some()
        && device.service(ServiceKind::AirPlay).is_some()
}

/// Update the identifiers, name and address of a configuration from a discovered device.
///
/// The address changes only if the device does not have the stored address anymore, or if the
/// stored address is a link-local IPv6 address, see [`new_address`]. This is also done for an
/// address entered by the user: the device matched by its identifiers.
///
/// The name is taken as [`clean_text`] gives it, and an identifier that is not a [`usable_id`]
/// is left out, so that the device still passes [`DeviceConfig::check`].
///
/// Returns `true` if something changed.
pub fn update_config(cfg: &mut DeviceConfig, device: &Device) -> bool {
    apply(cfg, device.identifiers(), device.name(), &device.addresses)
}

/// [`update_config`] with the values of the device.
fn apply<'a>(
    cfg: &mut DeviceConfig,
    ids: impl Iterator<Item = &'a str>,
    name: &str,
    addresses: &[Address],
) -> bool {
    let mut changed = false;
    let ids = ids.filter(|id| usable_id(id));
    for id in merge_ids(&mut cfg.known_ids, ids) {
        info!("[{}] new identifier: {id}", cfg.name);
        changed = true;
    }
    let name = clean_text(name);
    if !name.is_empty() && *name != *cfg.name {
        info!("[{}] name changed to {}", cfg.name, RemoteText(&name));
        cfg.name = name.into_owned();
        changed = true;
    }
    if let Some(ip) = new_address(cfg.address, addresses) {
        info!("[{}] address changed to {ip}", cfg.name);
        cfg.address = Some(ip);
        changed = true;
    }
    changed
}

/// The address to store, if the device does not have the stored one anymore: see
/// [`pick_address`]. `None` if there is no such address. A stored link-local address counts as
/// gone.
fn new_address(stored: Option<IpAddr>, found: &[Address]) -> Option<IpAddr> {
    if stored.is_some_and(|a| !is_link_local(a) && found.iter().any(|f| f.ip == a)) {
        return None;
    }
    pick_address(found)
}

/// The address of a device to store: the first IPv4 address, else the first IPv6 address that is
/// not link-local. `None` if there is no such address. The configuration has no scope id, and a
/// link-local address needs one.
pub fn pick_address(found: &[Address]) -> Option<IpAddr> {
    let ips = || found.iter().map(|f| f.ip);
    ips()
        .find(IpAddr::is_ipv4)
        .or_else(|| ips().find(|ip| ip.is_ipv6() && !is_link_local(*ip)))
}

/// Returns `true` for a link-local IPv6 address.
const fn is_link_local(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local())
}

/// Add the ids that are not known yet and return them. Known ids are kept: a scan may not see
/// all services.
fn merge_ids<'a>(
    known: &mut Vec<String>,
    ids: impl Iterator<Item = &'a str>,
) -> impl Iterator<Item = &'a str> {
    ids.filter(|id| {
        if known.iter().any(|k| k == id) {
            return false;
        }
        known.push((*id).to_string());
        true
    })
}

/// Returns `true` if both lists have the same ids, in any order.
pub fn same_ids(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|id| b.contains(id)) && b.iter().all(|id| a.contains(id))
}

/// Scan for AirPlay devices that can join the group of an Apple TV: (output uid, name).
///
/// `own_uid` is the output uid of the Apple TV. It is left out.
pub async fn scan_airplay_outputs(
    own_uid: Option<&str>,
) -> Result<Vec<(String, String)>, ratv::Error> {
    let mut options = ScanOptions::default();
    options.timeout = SCAN_TIMEOUT;
    options.services = vec![ServiceKind::AirPlay];
    let devices = scan(&options).await?;
    Ok(devices
        .iter()
        .filter_map(|d| {
            let uid = d.output_uid()?;
            if own_uid == Some(uid) {
                return None;
            }
            Some((uid.to_string(), d.name().to_string()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_known_ids() {
        let mut known = vec!["a".to_string(), "b".to_string()];
        assert_eq!(0, merge_ids(&mut known, ["b"].into_iter()).count());
        assert_eq!(
            vec!["c"],
            merge_ids(&mut known, ["c", "a"].into_iter()).collect::<Vec<_>>()
        );
        assert_eq!(vec!["a", "b", "c"], known);
    }

    #[test]
    fn address_changes_only_when_gone() {
        let a: IpAddr = "192.0.2.6".parse().expect("ip");
        let b: IpAddr = "192.0.2.7".parse().expect("ip");
        let v6: IpAddr = "fe80::1".parse().expect("ip");
        let found = |ips: &[IpAddr]| ips.iter().map(|&ip| Address::from(ip)).collect::<Vec<_>>();
        assert_eq!(None, new_address(Some(a), &found(&[b, a])));
        assert_eq!(None, new_address(Some(a), &[]));
        assert_eq!(Some(b), new_address(Some(a), &found(&[b, v6])));
        assert_eq!(Some(b), new_address(None, &found(&[b])));
    }

    #[test]
    fn new_address_is_ipv4_or_ipv6_that_is_not_link_local() {
        let v4: IpAddr = "192.0.2.6".parse().expect("ip");
        let global: IpAddr = "2001:db8::1".parse().expect("ip");
        let local: IpAddr = "fe80::1".parse().expect("ip");
        let found = |ips: &[IpAddr]| ips.iter().map(|&ip| Address::from(ip)).collect::<Vec<_>>();
        // IPv4 wins, also when it is not first.
        assert_eq!(Some(v4), new_address(None, &found(&[global, local, v4])));
        assert_eq!(Some(global), new_address(None, &found(&[local, global])));
        // Only link-local: no change.
        assert_eq!(None, new_address(None, &found(&[local])));
        assert_eq!(None, new_address(Some(v4), &found(&[local])));
        // A link-local address with a scope id is not stored: the scope id would be lost.
        let scoped = Address {
            ip: local,
            scope_id: 4,
        };
        assert_eq!(None, new_address(Some(v4), &[scoped]));
        // A stored link-local address counts as gone.
        assert_eq!(Some(v4), new_address(Some(local), &found(&[local, v4])));
        assert_eq!(
            Some(global),
            new_address(Some(local), &found(&[local, global]))
        );
        // Only link-local addresses: no change.
        assert_eq!(None, new_address(Some(local), &found(&[local])));
        // Another stored address that the device still has stays.
        assert_eq!(None, new_address(Some(global), &found(&[v4, global])));
    }

    #[test]
    fn update_changes_ids_name_and_address() {
        let old: IpAddr = "192.0.2.6".parse().expect("ip");
        let new: IpAddr = "192.0.2.7".parse().expect("ip");
        let mut cfg = crate::config_store::tests::device();
        cfg.known_ids = vec!["a".into()];
        cfg.name = "Den".into();
        cfg.address = Some(old);
        let at = |ip: IpAddr| [Address::from(ip)];

        // The same values are no change.
        assert!(!apply(&mut cfg, ["a"].into_iter(), "Den", &at(old)));
        // An empty name and an empty address list change nothing.
        assert!(!apply(&mut cfg, ["a"].into_iter(), "", &[]));
        assert_eq!(("Den", Some(old)), (cfg.name.as_str(), cfg.address));

        // Each part alone is a change.
        assert!(apply(&mut cfg, ["a", "b"].into_iter(), "Den", &at(old)));
        assert_eq!(vec!["a", "b"], cfg.known_ids);
        assert!(apply(&mut cfg, ["b"].into_iter(), "Living Room", &at(old)));
        assert_eq!("Living Room", cfg.name);
        assert!(apply(&mut cfg, std::iter::empty(), "Living Room", &at(new)));
        assert_eq!(Some(new), cfg.address);
        // Ids that the scan did not see are kept.
        assert_eq!(vec!["a", "b"], cfg.known_ids);

        // All parts in one call.
        assert!(apply(&mut cfg, ["c"].into_iter(), "Den", &at(old)));
        assert_eq!(vec!["a", "b", "c"], cfg.known_ids);
        assert_eq!(("Den", Some(old)), (cfg.name.as_str(), cfg.address));
        assert!(!apply(&mut cfg, ["c", "a"].into_iter(), "Den", &at(old)));
    }

    #[test]
    fn update_cleans_the_name_and_skips_bad_ids() {
        let mut cfg = crate::config_store::tests::device();
        cfg.known_ids = vec!["a".into()];
        cfg.name = "Den".into();
        let stored = cfg.clone();

        // The cleaned name is the stored name, and no identifier can be stored: no change.
        let long = "x".repeat(256);
        let bad = ["", "b\nc", long.as_str(), "a"];
        assert!(!apply(&mut cfg, bad.into_iter(), "D\ne\u{2028}n\r", &[]));
        // A name with only such characters keeps the stored name.
        assert!(!apply(&mut cfg, std::iter::empty(), "\n\u{1b}", &[]));
        assert_eq!(stored, cfg);

        let name = format!("Living\n Room{}", "\u{e5}".repeat(300));
        assert!(apply(&mut cfg, ["", "b"].into_iter(), &name, &[]));
        assert_eq!(vec!["a", "b"], cfg.known_ids);
        assert_eq!(255, cfg.name.chars().count());
        assert!(cfg.name.starts_with("Living Room\u{e5}"), "{}", cfg.name);
        assert_eq!(Ok(()), cfg.check());
        // The same report again is no change.
        assert!(!apply(&mut cfg, ["", "b"].into_iter(), &name, &[]));
    }

    #[test]
    fn same_ids_in_any_order() {
        let a = ["x".to_string(), "y".to_string()];
        let b = ["y".to_string(), "x".to_string()];
        assert!(same_ids(&a, &b));
        assert!(!same_ids(&a, &b[..1]));
    }
}
