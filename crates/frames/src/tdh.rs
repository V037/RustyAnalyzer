//! Dev helper: list the events a provider manifest declares (id, version, task/opcode names,
//! property names). Used to verify the hard-coded present event IDs (`frames-probe --manifest`).

use windows::Win32::System::Diagnostics::Etw::*;
use windows::core::GUID;

fn wstr(buf: &[u8], off: u32) -> String {
    if off == 0 || off as usize >= buf.len() {
        return String::new();
    }
    let u: Vec<u16> = buf[off as usize..]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&u)
}

/// One line per manifest event: `id vN opcode=.. task=.. name=.. props=[name:intype,..]`.
pub fn describe_provider(guid: &GUID) -> Result<Vec<String>, u32> {
    let mut size = 0u32;
    let rc = unsafe { TdhEnumerateManifestProviderEvents(guid, None, &mut size) };
    if rc != 122 && rc != 0 {
        return Err(rc);
    }
    let mut raw = vec![0u64; (size as usize).div_ceil(8)];
    let rc = unsafe {
        TdhEnumerateManifestProviderEvents(guid, Some(raw.as_mut_ptr().cast()), &mut size)
    };
    if rc != 0 {
        return Err(rc);
    }
    let info = unsafe { &*(raw.as_ptr() as *const PROVIDER_EVENT_INFO) };
    let descs = unsafe {
        std::slice::from_raw_parts(
            info.EventDescriptorsArray.as_ptr(),
            info.NumberOfEvents as usize,
        )
    };
    let mut out = Vec::new();
    for d in descs {
        let mut sz = 0u32;
        let _ = unsafe { TdhGetManifestEventInformation(guid, d, None, &mut sz) };
        let mut b = vec![0u64; (sz as usize).div_ceil(8).max(1)];
        let rc = unsafe {
            TdhGetManifestEventInformation(guid, d, Some(b.as_mut_ptr().cast()), &mut sz)
        };
        if rc != 0 {
            out.push(format!("{:#x} v{} (no info, rc={rc})", d.Id, d.Version));
            continue;
        }
        let bytes = unsafe { std::slice::from_raw_parts(b.as_ptr() as *const u8, b.len() * 8) };
        let tei = unsafe { &*(b.as_ptr() as *const TRACE_EVENT_INFO) };
        let props = unsafe {
            std::slice::from_raw_parts(
                tei.EventPropertyInfoArray.as_ptr(),
                tei.PropertyCount as usize,
            )
        };
        let ps: Vec<String> = props
            .iter()
            .map(|p| {
                format!("{}:{}", wstr(bytes, p.NameOffset), unsafe {
                    p.Anonymous1.nonStructType.InType
                })
            })
            .collect();
        out.push(format!(
            "{:#x} v{} kw={:#x} lvl={} op={} task={} opname={} ev={} props=[{}]",
            d.Id,
            d.Version,
            d.Keyword,
            d.Level,
            d.Opcode,
            wstr(bytes, tei.TaskNameOffset),
            wstr(bytes, tei.OpcodeNameOffset),
            wstr(bytes, unsafe { tei.Anonymous1.EventNameOffset }),
            ps.join(", ")
        ));
    }
    Ok(out)
}
