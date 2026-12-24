//! Network adapters and their throughput.
//!
//! The adapter list changes rarely, so it is cached and refreshed on an interval and on
//! change notifications. Byte counters are re-read every tick.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfEntry2, GetIpInterfaceEntry, GetUnicastIpAddressTable, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, MIB_IF_ROW2,
    MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW, MIB_UNICASTIPADDRESS_TABLE, NotifyIpInterfaceChange,
    NotifyUnicastIpAddressChange,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC};

use super::NetSample;
use crate::win::{contains_folded, fold_case, from_wide_nul};

const ADAPTER_REFRESH: Duration = Duration::from_secs(15);
const IF_TYPE_FASTETHER: u32 = 62;
const IF_TYPE_FASTETHER_FX: u32 = 69;
const IF_TYPE_GIGABITETHERNET: u32 = 117;
/// ConnectorPresent in `MIB_IF_ROW2::InterfaceAndOperStatusFlags`: there is a network port.
const CONNECTOR_PRESENT: u8 = 1 << 2;

/// Adapters whose name or description contains one of these are virtual or tunnel
/// interfaces that Task Manager's Performance page does not show.
const HIDDEN_ADAPTER_HINTS: [&str; 10] = ["VPN", "TAP", "TUNNEL", "WINTUN", "WIREGUARD", "TAILSCALE", "ZEROTIER", "DOCKER", "BLUETOOTH", "LOOPBACK"];

static ADAPTERS_CHANGED: AtomicBool = AtomicBool::new(false);
static SUBSCRIBE: Once = Once::new();

unsafe extern "system" fn on_interface_change(_context: *const c_void, _row: *const MIB_IPINTERFACE_ROW, _kind: MIB_NOTIFICATION_TYPE) {
    ADAPTERS_CHANGED.store(true, Ordering::Relaxed);
}

unsafe extern "system" fn on_address_change(_context: *const c_void, _row: *const MIB_UNICASTIPADDRESS_ROW, _kind: MIB_NOTIFICATION_TYPE) {
    ADAPTERS_CHANGED.store(true, Ordering::Relaxed);
}

struct Adapter {
    luid: u64,
    /// The interface's metric (Windows prefers the lowest) and index.
    order: (u32, u32),
    key: String,
    name_key: Option<String>,
    /// "Wi-Fi" or "Ethernet".
    kind: &'static str,
    friendly_name: String,
    ip_address: String,
    link_speed: u64,
}

#[derive(Default)]
pub struct NetSampler {
    adapters: Vec<Adapter>,
    refreshed: Option<Instant>,
    last_bytes: HashMap<String, (u64, u64, Instant)>,
}

impl NetSampler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self) -> Vec<NetSample> {
        self.refresh_adapters_if_due();
        let now = Instant::now();
        let mut samples = Vec::with_capacity(self.adapters.len());
        for adapter in &self.adapters {
            let mut row: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
            row.InterfaceLuid.Value = adapter.luid;
            if unsafe { GetIfEntry2(&mut row) } != 0 {
                ADAPTERS_CHANGED.store(true, Ordering::Relaxed); // adapter removed; re-enumerate on the next tick
                continue;
            }

            let (sent, received) = (row.OutOctets, row.InOctets);
            let mut send_rate = 0.0;
            let mut receive_rate = 0.0;
            if let Some((last_sent, last_received, at)) = self.last_bytes.get(&adapter.key) {
                let elapsed = (now - *at).as_secs_f64().max(0.001);
                send_rate = sent.saturating_sub(*last_sent) as f64 / elapsed;
                receive_rate = received.saturating_sub(*last_received) as f64 / elapsed;
            }
            self.last_bytes.insert(adapter.key.clone(), (sent, received, now));

            let speed_bytes = adapter.link_speed as f64 / 8.0;
            samples.push(NetSample {
                key: adapter.key.clone(),
                name_key: adapter.name_key.clone(),
                name: adapter.kind.to_string(),
                description: adapter.friendly_name.clone(),
                ip_address: adapter.ip_address.clone(),
                link_speed_bits_per_second: adapter.link_speed.min(i64::MAX as u64) as i64,
                send_bytes_per_second: send_rate,
                receive_bytes_per_second: receive_rate,
                utilization_percent: if speed_bytes <= 0.0 { 0.0 } else { ((send_rate + receive_rate) / speed_bytes * 100.0).min(100.0) },
            });
        }
        samples
    }

    fn refresh_adapters_if_due(&mut self) {
        // Subscribed on first use, which is always a background sample.
        SUBSCRIBE.call_once(|| unsafe {
            let mut handle: HANDLE = std::ptr::null_mut();
            NotifyIpInterfaceChange(AF_UNSPEC, Some(on_interface_change), std::ptr::null(), 0, &mut handle);
            let mut handle: HANDLE = std::ptr::null_mut();
            NotifyUnicastIpAddressChange(AF_UNSPEC, Some(on_address_change), std::ptr::null(), 0, &mut handle);
        });

        let changed = ADAPTERS_CHANGED.swap(false, Ordering::Relaxed);
        if !changed && self.refreshed.is_some_and(|at| at.elapsed() < ADAPTER_REFRESH) {
            return;
        }
        self.refreshed = Some(Instant::now());

        // On failure the previous list stays.
        if let Some(adapters) = enumerate_adapters() {
            self.last_bytes.retain(|key, _| adapters.iter().any(|adapter| adapter.key == *key));
            self.adapters = adapters;
        }
    }
}

/// The shown adapters, each with its first IPv4 address.
///
/// Addresses first (a handful), then one query per interface that has one. The documented
/// alternative, GetAdaptersAddresses, returns the same facts but also collects DHCP and DNS
/// settings nobody asked for: that loads four more DLLs, waits for the DHCP client service and
/// takes several times longer.
fn enumerate_adapters() -> Option<Vec<Adapter>> {
    let mut table: *mut MIB_UNICASTIPADDRESS_TABLE = std::ptr::null_mut();
    if unsafe { GetUnicastIpAddressTable(AF_INET, &mut table) } != 0 || table.is_null() {
        return None;
    }

    let mut adapters: Vec<Adapter> = Vec::new();
    // SAFETY: the system returned NumEntries rows, which stay valid until FreeMibTable.
    let addresses = unsafe { std::slice::from_raw_parts((&raw const (*table).Table).cast::<MIB_UNICASTIPADDRESS_ROW>(), (*table).NumEntries as usize) };
    for address in addresses {
        // SAFETY: an AF_INET table holds IPv4 addresses; the LUID is plain data either way.
        let (bytes, luid) = unsafe { (address.Address.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes(), address.InterfaceLuid.Value) };
        if bytes[0] == 127 || adapters.iter().any(|known| known.luid == luid) {
            continue;
        }

        let mut row: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
        row.InterfaceLuid.Value = luid;
        if unsafe { GetIfEntry2(&mut row) } != 0 {
            continue; // removed in between
        }

        let ip_address = format!("{}.{}.{}.{}", bytes[0], bytes[1], bytes[2], bytes[3]);
        let (friendly_name, description) = (from_wide_nul(&row.Alias), from_wide_nul(&row.Description));
        if !is_visible(row.OperStatus == IfOperStatusUp, row.Type, &ip_address, &friendly_name, &description) {
            continue;
        }

        // In the order Windows prefers them, as GetAdaptersAddresses lists them. The table's own
        // order is not documented.
        let order = (interface_metric(luid), address.InterfaceIndex);
        let position = adapters.partition_point(|known| known.order < order);
        let (guid, tail) = (row.InterfaceGuid, row.InterfaceGuid.data4);
        adapters.insert(position, Adapter {
            luid,
            order,
            // The adapter name the system uses: the interface's GUID in braces, upper case.
            key: format!(
                "net:{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
                guid.data1, guid.data2, guid.data3, tail[0], tail[1], tail[2], tail[3], tail[4], tail[5], tail[6], tail[7]
            ),
            name_key: name_key(row.InterfaceAndOperStatusFlags._bitfield, &friendly_name),
            kind: if row.Type == IF_TYPE_IEEE80211 { "Wi-Fi" } else { "Ethernet" },
            friendly_name,
            ip_address,
            link_speed: if row.ReceiveLinkSpeed == u64::MAX { 0 } else { row.ReceiveLinkSpeed },
        });
    }
    unsafe { FreeMibTable(table.cast()) };
    Some(adapters)
}

/// A real adapter keeps its GUID, and a name such as "Ethernet 2" can pass to another one.
fn name_key(flags: u8, friendly_name: &str) -> Option<String> {
    (flags & CONNECTOR_PRESENT == 0 && !friendly_name.is_empty()).then(|| format!("net:{friendly_name}"))
}

fn interface_metric(luid: u64) -> u32 {
    let mut row: MIB_IPINTERFACE_ROW = unsafe { std::mem::zeroed() };
    row.Family = AF_INET;
    row.InterfaceLuid.Value = luid;
    if unsafe { GetIpInterfaceEntry(&mut row) } == 0 { row.Metric } else { u32::MAX }
}

fn is_visible(up: bool, interface_type: u32, ip_address: &str, name: &str, description: &str) -> bool {
    if !up || ip_address.trim().is_empty() {
        return false;
    }

    if !matches!(interface_type, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_GIGABITETHERNET | IF_TYPE_FASTETHER | IF_TYPE_FASTETHER_FX | IF_TYPE_IEEE80211) {
        return false;
    }

    let text = fold_case(&format!("{name} {description}"));
    !HIDDEN_ADAPTER_HINTS.iter().any(|hint| contains_folded(&text, hint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_virtual_down_and_addressless_adapters() {
        assert!(is_visible(true, IF_TYPE_ETHERNET_CSMACD, "192.168.1.20", "Ethernet", "Intel(R) I225-V"));
        assert!(is_visible(true, IF_TYPE_IEEE80211, "10.0.0.5", "Wi-Fi", "Intel(R) Wi-Fi 6 AX200"));
        assert!(!is_visible(false, IF_TYPE_ETHERNET_CSMACD, "192.168.1.20", "Ethernet", "Intel"));
        assert!(!is_visible(true, IF_TYPE_ETHERNET_CSMACD, "", "Ethernet", "Intel"));
        assert!(!is_visible(true, 131, "10.0.0.1", "Tunnel", "Microsoft Teredo"));
        assert!(!is_visible(true, IF_TYPE_ETHERNET_CSMACD, "10.8.0.2", "OpenVPN TAP-Windows6", "TAP adapter"));
        assert!(!is_visible(true, IF_TYPE_ETHERNET_CSMACD, "172.17.0.1", "vEthernet (Docker)", "Hyper-V Virtual Ethernet Adapter"));
        assert!(!is_visible(true, IF_TYPE_ETHERNET_CSMACD, "100.64.0.1", "Tailscale", "Tailscale Tunnel"));
    }

    #[test]
    fn only_software_adapters_are_known_by_name() {
        assert_eq!(name_key(0, "vEthernet (Default Switch)").as_deref(), Some("net:vEthernet (Default Switch)"));
        assert_eq!(name_key(0b101, "Ethernet 5"), None);
        assert_eq!(name_key(CONNECTOR_PRESENT, "Ethernet 3"), None);
        assert_eq!(name_key(0, ""), None);
    }

    #[test]
    fn live_sampling_reports_sane_rates() {
        let mut sampler = NetSampler::new();
        let _ = sampler.sample();
        std::thread::sleep(Duration::from_millis(200));
        for adapter in sampler.sample() {
            assert!(adapter.key.starts_with("net:{"));
            assert!(adapter.send_bytes_per_second >= 0.0 && adapter.receive_bytes_per_second >= 0.0);
            assert!((0.0..=100.0).contains(&adapter.utilization_percent));
            assert!(!adapter.ip_address.is_empty());
        }
    }
}
