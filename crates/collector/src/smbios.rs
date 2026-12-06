//! SMBIOS (raw firmware table 'RSMB') parsing for memory devices (type 17).

use crate::locator::{parse_locator, parse_socket};
use model::DimmInfo;

/// Walk SMBIOS structure table bytes and return all type-17 structures as DimmInfo.
pub fn parse_structures(table: &[u8]) -> Vec<DimmInfo> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= table.len() {
        let ty = table[pos];
        let len = table[pos + 1] as usize;
        if len < 4 || pos + len > table.len() {
            break;
        }
        let formatted = &table[pos..pos + len];
        // String set follows the formatted area, terminated by a double NUL.
        let mut end = pos + len;
        let strings_start = end;
        loop {
            if end + 1 >= table.len() {
                end = table.len();
                break;
            }
            if table[end] == 0 && table[end + 1] == 0 {
                end += 2;
                break;
            }
            end += 1;
        }
        let strings = &table[strings_start..end.min(table.len())];
        if ty == 127 {
            break;
        }
        if ty == 17 {
            out.push(parse_type17(formatted, strings));
        }
        pos = end;
    }
    out
}

fn get_string(strings: &[u8], idx: u8) -> String {
    if idx == 0 {
        return String::new();
    }
    strings
        .split(|&b| b == 0)
        .nth(idx as usize - 1)
        .map(|s| String::from_utf8_lossy(s).trim().to_string())
        .unwrap_or_default()
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))
}
fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

pub fn memory_type_name(code: u8) -> String {
    match code {
        0x01 => "Other",
        0x02 => "Unknown",
        0x03 => "DRAM",
        0x04 => "EDRAM",
        0x05 => "VRAM",
        0x06 => "SRAM",
        0x07 => "RAM",
        0x08 => "ROM",
        0x09 => "Flash",
        0x0A => "EEPROM",
        0x0B => "FEPROM",
        0x0C => "EPROM",
        0x0D => "CDRAM",
        0x0E => "3DRAM",
        0x0F => "SDRAM",
        0x10 => "SGRAM",
        0x11 => "RDRAM",
        0x12 => "DDR",
        0x13 => "DDR2",
        0x14 => "DDR2 FB-DIMM",
        0x18 => "DDR3",
        0x19 => "FBD2",
        0x1A => "DDR4",
        0x1B => "LPDDR",
        0x1C => "LPDDR2",
        0x1D => "LPDDR3",
        0x1E => "LPDDR4",
        0x1F => "Logical non-volatile",
        0x20 => "HBM",
        0x21 => "HBM2",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        0x24 => "HBM3",
        _ => "Unknown",
    }
    .to_string()
}

fn parse_type17(d: &[u8], strings: &[u8]) -> DimmInfo {
    let byte = |o: usize| d.get(o).copied().unwrap_or(0);
    let size_word = u16_at(d, 0x0C).unwrap_or(0);
    let capacity_bytes: u64 = match size_word {
        0 | 0xFFFF => 0,
        0x7FFF => (u32_at(d, 0x1C).unwrap_or(0) & 0x7FFF_FFFF) as u64 * 1024 * 1024,
        w if w & 0x8000 != 0 => (w & 0x7FFF) as u64 * 1024,
        w => w as u64 * 1024 * 1024,
    };
    let mut speed = u16_at(d, 0x15).unwrap_or(0) as u32;
    let mut cfg = u16_at(d, 0x20).unwrap_or(0) as u32;
    if speed == 0xFFFF {
        speed = u32_at(d, 0x54).unwrap_or(0);
    }
    if cfg == 0xFFFF {
        cfg = u32_at(d, 0x58).unwrap_or(0);
    }
    let data_width = match u16_at(d, 0x0A).unwrap_or(0) {
        0xFFFF => 0,
        w => w,
    };
    let detail = u16_at(d, 0x13).unwrap_or(0);
    let device_locator = get_string(strings, byte(0x10));
    let bank_label = get_string(strings, byte(0x11));
    let (channel, slot) = parse_locator(&device_locator);
    let socket = parse_socket(&bank_label, &device_locator);
    DimmInfo {
        populated: capacity_bytes > 0,
        socket,
        channel,
        slot,
        device_locator,
        bank_label,
        capacity_bytes,
        speed_mts: speed,
        configured_speed_mts: cfg,
        manufacturer: get_string(strings, byte(0x17)),
        serial_number: get_string(strings, byte(0x18)),
        part_number: get_string(strings, byte(0x1A)),
        memory_type: memory_type_name(byte(0x12)),
        // ECC modules report 72 (64 data + 8 check); only 64 carry payload.
        data_width_bits: if data_width == 72 { 64 } else { data_width },
        ranks: byte(0x1B) & 0x0F,
        registered: detail & (1 << 13) != 0,
    }
}

/// Parse a raw `RawSMBIOSData` blob (as returned by GetSystemFirmwareTable 'RSMB').
pub fn parse_raw(raw: &[u8]) -> Result<Vec<DimmInfo>, String> {
    if raw.len() < 8 {
        return Err("SMBIOS table too short".into());
    }
    let len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    let end = (8 + len).min(raw.len());
    Ok(parse_structures(&raw[8..end]))
}

fn is_placeholder(d: &DimmInfo) -> bool {
    d.manufacturer.contains("_Manufacturer") || d.part_number.contains("_PartNumber") || d.device_locator.eq_ignore_ascii_case("NO DIMM")
}

#[cfg(windows)]
pub fn read_dimms() -> Result<Vec<DimmInfo>, String> {
    use windows::Win32::System::SystemInformation::{FIRMWARE_TABLE_PROVIDER, GetSystemFirmwareTable};
    let sig = FIRMWARE_TABLE_PROVIDER(u32::from_be_bytes(*b"RSMB"));
    let size = unsafe { GetSystemFirmwareTable(sig, 0, None) };
    if size == 0 {
        return Err("GetSystemFirmwareTable(RSMB) returned no data".into());
    }
    let mut buf = vec![0u8; size as usize];
    let got = unsafe { GetSystemFirmwareTable(sig, 0, Some(&mut buf)) };
    if got == 0 || got > size {
        return Err("GetSystemFirmwareTable(RSMB) failed".into());
    }
    buf.truncate(got as usize);
    let mut dimms = parse_raw(&buf)?;
    // Some firmware (AMI defaults) emits placeholder empty type-17 entries
    // ("A1_DIMM0", manufacturer "A1_Manufacturer0") or "NO DIMM" rows with no usable
    // locator. They are not real slots; drop them if real entries remain.
    let real: Vec<DimmInfo> = dimms
        .iter()
        .filter(|d| d.populated || (d.channel.is_some() && !is_placeholder(d)))
        .cloned()
        .collect();
    if !real.is_empty() {
        dimms = real;
    }
    if dimms.is_empty() {
        return Err("no SMBIOS type 17 (memory device) entries found".into());
    }
    Ok(dimms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type17(size: u16, locator: u8, bank: u8, strings: &[&str]) -> Vec<u8> {
        let mut d = vec![0u8; 0x22];
        d[0] = 17;
        d[1] = 0x22;
        d[4..6].copy_from_slice(&[0xFF, 0xFF]);
        d[0x0A..0x0C].copy_from_slice(&64u16.to_le_bytes());
        d[0x0C..0x0E].copy_from_slice(&size.to_le_bytes());
        d[0x10] = locator;
        d[0x11] = bank;
        d[0x12] = 0x1A;
        d[0x13..0x15].copy_from_slice(&(1u16 << 13).to_le_bytes());
        d[0x15..0x17].copy_from_slice(&2400u16.to_le_bytes());
        d[0x17] = 3;
        d[0x18] = 4;
        d[0x1A] = 5;
        d[0x1B] = 2;
        d[0x20..0x22].copy_from_slice(&2400u16.to_le_bytes());
        for s in strings {
            d.extend_from_slice(s.as_bytes());
            d.push(0);
        }
        if strings.is_empty() {
            d.push(0);
        }
        d.push(0);
        d
    }

    #[test]
    fn parses_populated_and_empty() {
        let mut t = Vec::new();
        // a type-1 structure first, with strings, to exercise skipping
        t.extend_from_slice(&[1, 4, 0, 0]);
        t.extend_from_slice(b"x\0y\0\0");
        t.extend(type17(16384, 1, 2, &["DIMM_B1", "NODE 1", "Samsung", "SN123", "M393A4K40BB1"]));
        t.extend(type17(0, 1, 2, &["DIMM_A1", "NODE 1"]));
        t.extend_from_slice(&[127, 4, 0, 0, 0, 0]);
        let d = parse_structures(&t);
        assert_eq!(d.len(), 2);
        let a = &d[0];
        assert!(a.populated);
        assert_eq!(a.capacity_bytes, 16 << 30);
        assert_eq!(a.device_locator, "DIMM_B1");
        assert_eq!(a.bank_label, "NODE 1");
        assert_eq!((a.channel, a.slot, a.socket), (Some('B'), Some(1), 0));
        assert_eq!(a.speed_mts, 2400);
        assert_eq!(a.configured_speed_mts, 2400);
        assert_eq!(a.manufacturer, "Samsung");
        assert_eq!(a.serial_number, "SN123");
        assert_eq!(a.part_number, "M393A4K40BB1");
        assert_eq!(a.memory_type, "DDR4");
        assert_eq!(a.data_width_bits, 64);
        assert_eq!(a.ranks, 2);
        assert!(a.registered);
        assert!(!d[1].populated);
        assert_eq!(d[1].channel, Some('A'));
    }

    #[test]
    fn extended_size() {
        let mut s = type17(0x7FFF, 0, 0, &[]);
        s[0x1C..0x20].copy_from_slice(&65536u32.to_le_bytes());
        let d = parse_structures(&s);
        assert_eq!(d[0].capacity_bytes, 64 << 30);
    }
}
