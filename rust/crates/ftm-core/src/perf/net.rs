//! Network adapters and their throughput.
//!
//! The adapter list changes rarely but a full enumeration costs milliseconds on machines
//! with many virtual adapters, so it is cached and refreshed on an interval and on change
//! notifications. Byte counters are re-read every tick.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, HANDLE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, GetIfEntry2, IF_TYPE_ETHERNET_CSMACD,
    IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH, MIB_IF_ROW2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW,
    NotifyIpInterfaceChange, NotifyUnicastIpAddressChange,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC};

use super::NetSample;
use crate::win::{contains_folded, fold_case, from_wide_ptr};

const ADAPTER_REFRESH: Duration = Duration::from_secs(15);
const IF_TYPE_FASTETHER: u32 = 62;
const IF_TYPE_FASTETHER_FX: u32 = 69;
const IF_TYPE_GIGABITETHERNET: u32 = 117;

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
    key: String,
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

fn enumerate_adapters() -> Option<Vec<Adapter>> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 16 * 1024u32;
    let mut buffer: Vec<u64> = Vec::new();
    for _ in 0..4 {
        buffer = vec![0u64; (size as usize).div_ceil(8)];
        let status = unsafe { GetAdaptersAddresses(AF_INET as u32, flags, std::ptr::null(), buffer.as_mut_ptr().cast(), &mut size) };
        if status == 0 {
            break;
        }
        if status != ERROR_BUFFER_OVERFLOW {
            return None;
        }
        buffer.clear();
    }
    if buffer.is_empty() {
        return None;
    }

    let mut adapters = Vec::new();
    let mut current = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: the list was written by the system into `buffer`, which outlives the walk;
    // every pointer in it leads into the same buffer.
    unsafe {
        while !current.is_null() {
            let adapter = &*current;
            current = adapter.Next;

            let friendly_name = from_wide_ptr(adapter.FriendlyName);
            let description = from_wide_ptr(adapter.Description);
            let ip_address = first_ipv4(adapter);
            if !is_visible(adapter.OperStatus == IfOperStatusUp, adapter.IfType, &ip_address, &friendly_name, &description) {
                continue;
            }

            let id = std::ffi::CStr::from_ptr(adapter.AdapterName.cast()).to_string_lossy().into_owned();
            adapters.push(Adapter {
                luid: adapter.Luid.Value,
                key: format!("net:{id}"),
                kind: if adapter.IfType == IF_TYPE_IEEE80211 { "Wi-Fi" } else { "Ethernet" },
                friendly_name,
                ip_address,
                link_speed: if adapter.ReceiveLinkSpeed == u64::MAX { 0 } else { adapter.ReceiveLinkSpeed },
            });
        }
    }
    Some(adapters)
}

unsafe fn first_ipv4(adapter: &IP_ADAPTER_ADDRESSES_LH) -> String {
    let mut unicast = adapter.FirstUnicastAddress;
    // SAFETY: see enumerate_adapters; the caller keeps the buffer alive.
    unsafe {
        while !unicast.is_null() {
            let address = &*unicast;
            unicast = address.Next;
            let socket = address.Address.lpSockaddr;
            if socket.is_null() || address.Address.iSockaddrLength < 8 || (*socket).sa_family != AF_INET {
                continue;
            }

            // sockaddr_in: family (2), port (2), then the four address bytes.
            let bytes = std::slice::from_raw_parts(socket.cast::<u8>(), 8);
            if bytes[4] == 127 {
                continue;
            }
            return format!("{}.{}.{}.{}", bytes[4], bytes[5], bytes[6], bytes[7]);
        }
    }
    String::new()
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
