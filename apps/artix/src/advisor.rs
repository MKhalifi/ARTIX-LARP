//! Startup hardware health advisor for `artix` (read-only, sub-millisecond, no
//! admin rights): whether desktop RAM runs below its SMBIOS rated speed
//! (XMP / EXPO off in the BIOS).
//!
//! Ported (reduced) from gamingwithhomie/artix (`apps/artix/src/advisor.rs`,
//! GPL-3.0-or-later, main at 459db13). Not ported: its NVIDIA shader-heap
//! check, since `artix_gpu::nvprofile` already sets the heap at startup.
//!
//! Set `ARTIX_NO_ADVISOR=1` to silence.

#[cfg(windows)]
pub fn check() {
    if std::env::var("ARTIX_NO_ADVISOR").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    if let Some((configured, rated)) = check_ram_below_rated() {
        let line = format!(
            "[advisor] Desktop RAM is running at {configured} MT/s (rated {rated} MT/s - XMP/EXPO appears off in the BIOS)."
        );
        eprintln!("{line}");
        tracing::info!("{line}");
    }
}

#[cfg(not(windows))]
pub fn check() {}

/// Reads SMBIOS Type 17 (Memory Device) tables via `GetSystemFirmwareTable('RSMB', 0)`.
/// Returns `Some((configured_mts, rated_mts))` if any populated DIMM is running
/// meaningfully below its rated speed (e.g., 2133 vs 3200 MT/s).
#[cfg(windows)]
fn check_ram_below_rated() -> Option<(u16, u16)> {
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    unsafe extern "system" {
        fn GetSystemFirmwareTable(
            provider: u32,
            id: u32,
            buf: *mut u8,
            size: u32,
        ) -> u32;
    }
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if size < 16 || size > 4 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let got = unsafe { GetSystemFirmwareTable(RSMB, 0, buf.as_mut_ptr(), size) };
    if got < 16 {
        return None;
    }
    // RawSMBIOSData header is 8 bytes; table data starts at offset 8.
    let data = &buf[8..got as usize];
    let mut i = 0usize;
    let mut worst: Option<(u16, u16)> = None;
    while i + 4 <= data.len() {
        let kind = data[i];
        let len = data[i + 1] as usize;
        if len < 4 || i + len > data.len() {
            break;
        }
        // SMBIOS Type 17: Memory Device
        // Offset 0x0C: Size (u16, 0 = empty slot)
        // Offset 0x15: Speed (rated MT/s, u16)
        // Offset 0x20: Configured Memory Speed (MT/s, u16, SMBIOS 2.7+)
        if kind == 17 && len >= 0x22 {
            let mem_size = u16::from_le_bytes([data[i + 0x0C], data[i + 0x0D]]);
            let rated = u16::from_le_bytes([data[i + 0x15], data[i + 0x16]]);
            let configured = u16::from_le_bytes([data[i + 0x20], data[i + 0x21]]);
            if mem_size != 0
                && rated >= 2400
                && rated < 20000
                && configured >= 1600
                && configured + 200 < rated
            {
                worst = Some(match worst {
                    Some((c, r)) if c <= configured => (c, r),
                    _ => (configured, rated),
                });
            }
        }
        // Advance past formatted area + double-NUL string section
        let mut j = i + len;
        while j + 1 < data.len() {
            if data[j] == 0 && data[j + 1] == 0 {
                j += 2;
                break;
            }
            j += 1;
        }
        i = j;
    }
    worst
}
