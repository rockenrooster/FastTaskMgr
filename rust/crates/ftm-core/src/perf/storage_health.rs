//! SSD temperature and remaining life, read from the drive's own health log.

use windows_sys::Win32::System::Ioctl::IOCTL_STORAGE_QUERY_PROPERTY;

use crate::win::bytes::{i32_at, u16_at, u64_at};
use crate::win::{Handle, device_io_control, open_physical_drive};

const BUS_TYPE_SATA: i32 = 11;
const BUS_TYPE_NVME: i32 = 17;
const STORAGE_DEVICE_PROPERTY: u32 = 0;
const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
const STORAGE_DEVICE_PROTOCOL_SPECIFIC_PROPERTY: u32 = 50;
const STORAGE_DEVICE_TEMPERATURE_PROPERTY: u32 = 52;
const PROTOCOL_TYPE_ATA: u32 = 2;
const PROTOCOL_TYPE_NVME: u32 = 3;
const PROTOCOL_DATA_TYPE_LOG_PAGE: u32 = 2; // NVMeDataTypeLogPage and AtaDataTypeLogPage
const NVME_LOG_PAGE_HEALTH_INFO: u32 = 2;
const ATA_LOG_DEVICE_STATISTICS: u32 = 4;
const ATA_STATISTICS_PAGE_TEMPERATURE: u32 = 5;
const ATA_STATISTICS_PAGE_SOLID_STATE: u32 = 7;
const LOG_PAGE_LENGTH: usize = 512;
const PROPERTY_QUERY_HEADER_LENGTH: usize = 8; // STORAGE_PROPERTY_QUERY up to AdditionalParameters
const PROTOCOL_DATA_LENGTH: usize = 40; // STORAGE_PROTOCOL_SPECIFIC_DATA
const PROTOCOL_DESCRIPTOR_HEADER_LENGTH: usize = 8; // STORAGE_PROTOCOL_DATA_DESCRIPTOR up to the protocol data

/// Temperature and remaining life of an SSD; either can be missing if the drive does not report it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StorageHealth {
    pub temperature_celsius: Option<f64>,
    pub life_remaining_percent: Option<i32>,
}

/// Reads an internal SSD's temperature and remaining life. `None` for anything else: hard
/// drives are left alone so polling can never spin one up, and virtual or USB disks do not
/// report these. Works without elevation because the device is opened with no access rights.
pub fn query(disk_index: u32) -> Option<StorageHealth> {
    let device = open_physical_drive(disk_index);
    if !device.is_valid() {
        return None;
    }

    match query_bus_type(&device) {
        BUS_TYPE_NVME => Some(read_nvme_health(&device)),
        BUS_TYPE_SATA if is_confirmed_solid_state(&device) => Some(read_sata_health(&device)),
        _ => None,
    }
}

/// Decodes an NVMe SMART / Health Information log page.
pub fn parse_nvme_health_log(log: &[u8]) -> StorageHealth {
    let kelvin = u16_at(log, 1).unwrap_or(0);
    let percentage_used = log.get(5).copied().unwrap_or(0) as i32; // may exceed 100 once the rated endurance is passed
    StorageHealth {
        temperature_celsius: (kelvin != 0).then(|| kelvin as f64 - 273.15),
        life_remaining_percent: Some((100 - percentage_used).max(0)),
    }
}

/// Decodes one statistic from an ATA Device Statistics page; `None` unless it is flagged
/// both supported and valid.
pub fn parse_ata_statistic(page: &[u8], offset: usize) -> Option<i32> {
    let value = u64_at(page, offset)?;
    (value >> 62 == 3).then_some((value & 0xFF) as u8 as i8 as i32)
}

fn read_nvme_health(device: &Handle) -> StorageHealth {
    match query_log_page(device, PROTOCOL_TYPE_NVME, NVME_LOG_PAGE_HEALTH_INFO, 0) {
        Some(log) => parse_nvme_health_log(&log),
        None => StorageHealth { temperature_celsius: query_temperature_property(device), life_remaining_percent: None },
    }
}

fn read_sata_health(device: &Handle) -> StorageHealth {
    let mut temperature = query_temperature_property(device);
    if temperature.is_none() {
        temperature = query_log_page(device, PROTOCOL_TYPE_ATA, ATA_LOG_DEVICE_STATISTICS, ATA_STATISTICS_PAGE_TEMPERATURE)
            .and_then(|page| parse_ata_statistic(&page, 8))
            .map(|celsius| celsius as f64);
    }

    let percentage_used =
        query_log_page(device, PROTOCOL_TYPE_ATA, ATA_LOG_DEVICE_STATISTICS, ATA_STATISTICS_PAGE_SOLID_STATE).and_then(|page| parse_ata_statistic(&page, 8));
    StorageHealth { temperature_celsius: temperature, life_remaining_percent: percentage_used.map(|used| (100 - used).max(0)) }
}

fn query_property(device: &Handle, property_id: u32, output_length: usize) -> Option<Vec<u8>> {
    let mut input = [0u8; PROPERTY_QUERY_HEADER_LENGTH + 4];
    input[..4].copy_from_slice(&property_id.to_le_bytes());
    let mut output = vec![0u8; output_length];
    device_io_control(device, IOCTL_STORAGE_QUERY_PROPERTY, &input, &mut output).filter(|returned| *returned > 0).map(|_| output)
}

fn query_bus_type(device: &Handle) -> i32 {
    const BUS_TYPE_OFFSET: usize = 28; // STORAGE_DEVICE_DESCRIPTOR.BusType
    query_property(device, STORAGE_DEVICE_PROPERTY, 64).and_then(|descriptor| i32_at(&descriptor, BUS_TYPE_OFFSET)).unwrap_or(-1)
}

// Unknown counts as "not an SSD": some SATA drivers do not answer this, and hard drives are
// never polled.
fn is_confirmed_solid_state(device: &Handle) -> bool {
    const INCURS_SEEK_PENALTY_OFFSET: usize = 8; // DEVICE_SEEK_PENALTY_DESCRIPTOR.IncursSeekPenalty
    query_property(device, STORAGE_DEVICE_SEEK_PENALTY_PROPERTY, 12).is_some_and(|descriptor| descriptor[INCURS_SEEK_PENALTY_OFFSET] == 0)
}

fn query_temperature_property(device: &Handle) -> Option<f64> {
    const INFO_COUNT_OFFSET: usize = 12; // STORAGE_TEMPERATURE_DATA_DESCRIPTOR.InfoCount
    const FIRST_TEMPERATURE_OFFSET: usize = 26; // TemperatureInfo[0].Temperature, in Celsius
    let descriptor = query_property(device, STORAGE_DEVICE_TEMPERATURE_PROPERTY, 128)?;
    if u16_at(&descriptor, INFO_COUNT_OFFSET)? == 0 {
        return None;
    }
    const NOT_REPORTED: u16 = 0x8000; // STORAGE_TEMPERATURE_VALUE_NOT_REPORTED
    u16_at(&descriptor, FIRST_TEMPERATURE_OFFSET).filter(|raw| *raw != NOT_REPORTED).map(|raw| raw as i16 as f64)
}

// The request is a STORAGE_PROPERTY_QUERY whose additional parameters are a
// STORAGE_PROTOCOL_SPECIFIC_DATA; the reply uses the same layout as a data descriptor.
fn query_log_page(device: &Handle, protocol_type: u32, log_page: u32, sub_page: u32) -> Option<Vec<u8>> {
    const REPLY_DATA_OFFSET_FIELD: usize = PROTOCOL_DESCRIPTOR_HEADER_LENGTH + 16; // ProtocolDataOffset
    let length = PROPERTY_QUERY_HEADER_LENGTH + PROTOCOL_DATA_LENGTH + LOG_PAGE_LENGTH;
    let mut request = vec![0u8; length];
    request[..4].copy_from_slice(&STORAGE_DEVICE_PROTOCOL_SPECIFIC_PROPERTY.to_le_bytes());
    let fields = [protocol_type, PROTOCOL_DATA_TYPE_LOG_PAGE, log_page, sub_page, PROTOCOL_DATA_LENGTH as u32, LOG_PAGE_LENGTH as u32];
    for (index, value) in fields.iter().enumerate() {
        let at = PROPERTY_QUERY_HEADER_LENGTH + index * 4;
        request[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    let mut reply = vec![0u8; length];
    let returned = device_io_control(device, IOCTL_STORAGE_QUERY_PROPERTY, &request, &mut reply)?;
    let data_offset = PROTOCOL_DESCRIPTOR_HEADER_LENGTH.checked_add(usize::try_from(i32_at(&reply, REPLY_DATA_OFFSET_FIELD)?).ok()?)?;
    reply.get(data_offset..data_offset.checked_add(LOG_PAGE_LENGTH)?).filter(|_| data_offset + LOG_PAGE_LENGTH <= returned).map(<[u8]>::to_vec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvme_health_log_decoding() {
        let mut log = vec![0u8; 512];
        log[1] = (332 & 0xFF) as u8; // 332 K, little endian
        log[2] = (332 >> 8) as u8;
        log[5] = 23; // percentage used
        let health = parse_nvme_health_log(&log);
        assert!((health.temperature_celsius.expect("temperature") - 58.85).abs() < 0.01);
        assert_eq!(health.life_remaining_percent, Some(77));

        log[5] = 120; // past rated endurance
        assert_eq!(parse_nvme_health_log(&log).life_remaining_percent, Some(0));
        assert_eq!(parse_nvme_health_log(&vec![0u8; 512]).temperature_celsius, None);
        assert_eq!(parse_nvme_health_log(&[]).life_remaining_percent, Some(100));
    }

    #[test]
    fn ata_statistics_need_the_supported_and_valid_flags() {
        let mut page = vec![0u8; 512];
        page[8..16].copy_from_slice(&0xC000_0000_0000_0029u64.to_le_bytes()); // supported, valid, 41
        assert_eq!(parse_ata_statistic(&page, 8), Some(41));
        assert_eq!(parse_ata_statistic(&vec![0u8; 512], 8), None);
        page[8..16].copy_from_slice(&0x8000_0000_0000_0029u64.to_le_bytes()); // supported only
        assert_eq!(parse_ata_statistic(&page, 8), None);
        assert_eq!(parse_ata_statistic(&page, 510), None);
    }

    #[test]
    fn missing_disks_report_nothing() {
        assert_eq!(query(4000), None);
    }
}
