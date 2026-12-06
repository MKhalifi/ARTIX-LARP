//! An output size the title does not list (3440x1440, 21:9; 5120x1440, 32:9), as the title's
//! own display size from the start.
//!
//! Ported from Darner (`apps/darner/src/native_1440p.rs`, `display_mode`,
//! GPL-3.0-or-later), its display mode part only.
//!
//! The title takes its display size (its window and so the host's swap chain
//! and output, its two UI targets, and the output its upscaler is made for)
//! from the mode of its list that matches the output setting: the one of the
//! same size, else the nearest of its five 16:9 sizes by `|width difference|
//! + |height difference|` (`0x2475C50`). With the stock list a 3440x1440
//! output gets 2560x1440 (880 away, against 1120 for 3840x2160). The output
//! setting itself reaches the title later, when its settings are applied:
//! the display size becomes 3440x1440, but with the height the same the
//! title does not send its notice of a new display size, so nothing made for
//! 2560x1440 is made again. The scene then follows 3440x1440 while the
//! window, the UI targets and the upscaler stay 2560x1440, and the frame is
//! part one width and part the other. So the list's last mode (the SDR mode)
//! is made the output itself, and the console's display reports that size
//! (`ARTIX_DISPLAY_MODE`, `artix_gpu::dxgi`): the title finds the output
//! listed, and every one of those sizes is the output's from the start. An
//! output the title lists already needs nothing.

/// The retail build these offsets are for (1.0.2.1, the BLAKE3 of the exe).
const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
/// The SDR mode: the last of the five display modes the title lists for its
/// output (16 bytes: width, height, refresh rate; the list is made at
/// `0x5A38910`, and nothing else reads this entry).
const SDR_MODE: usize = 0x0615_c100;
/// The BLAKE3 of the stock 16 bytes there (3840x2160 at 60 Hz). No bytes of
/// the title are kept here, only their hash.
const STOCK_SDR_MODE: &str = "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf";
/// The sizes of the title's mode list: four 16:9 sizes, then the SDR mode.
const LISTED_MODES: [(u32, u32); 5] = [(1280, 720), (1664, 936), (1920, 1080), (2560, 1440), (3840, 2160)];
/// The mode listed in place of the SDR mode for `output`, if one is needed.
pub fn display_mode(output: (u32, u32)) -> Option<(u32, u32)> {
    (!LISTED_MODES.contains(&output)).then_some(output)
}

/// Lists `output` in place of the SDR mode in the image at `base`, and has
/// the console's display report it, when the title does not list it. Call
/// before the title runs.
pub fn install(blake3_hex: &str, base: usize, output: Option<(u32, u32)>) {
    let Some((width, height)) = output.and_then(display_mode) else {
        return;
    };
    if blake3_hex != RETAIL_BUILD {
        println!("display        {width}x{height} left out: its display mode is known for the 1.0.2.1 retail build only");
        return;
    }
    let at = base + SDR_MODE;
    // SAFETY: the retail image (its hash) is mapped at `base`, and the 16
    // bytes at `SDR_MODE` lie in it; no title code runs yet.
    let old: [u8; 16] = unsafe { std::ptr::read_unaligned(at as *const [u8; 16]) };
    if blake3::hash(&old).to_hex().as_str() != STOCK_SDR_MODE {
        println!("display        {width}x{height} left out: the title's SDR mode is not the stock one");
        return;
    }
    // `ARTIX_DISPLAY_REPORT=0` (a test): the mode listed, but the console's
    // display still reported as 3840x2160, and so the UI pool left stock.
    if std::env::var("ARTIX_DISPLAY_REPORT").as_deref() == Ok("0") {
        let mut new = old;
        new[..4].copy_from_slice(&width.to_le_bytes());
        new[4..8].copy_from_slice(&height.to_le_bytes());
        // SAFETY: as below.
        match unsafe { artix_loader::patch(at, &old, &new) } {
            Ok(()) => println!("display        {width}x{height} listed in place of the title's 3840x2160 mode; the display reported as 3840x2160 (ARTIX_DISPLAY_REPORT=0)"),
            Err(e) => println!("display        {width}x{height} left out: the SDR mode not written: {e}"),
        }
        return;
    }
    let mut new = old;
    new[..4].copy_from_slice(&width.to_le_bytes());
    new[4..8].copy_from_slice(&height.to_le_bytes());
    // SAFETY: as above; the bytes are data the title reads at its mode list.
    match unsafe { artix_loader::patch(at, &old, &new) } {
        Ok(()) => {
            // SAFETY: no other thread runs yet.
            unsafe { std::env::set_var("ARTIX_DISPLAY_MODE", format!("{width}x{height}")) };
            println!("display        {width}x{height} listed in place of the title's 3840x2160 mode, reported as the display's (its back buffers' budget: `hooks` `backbuffer_budget`)");
        }
        Err(e) => {
            println!("display        {width}x{height} left out: the SDR mode not written: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unlisted_output_is_listed() {
        for output in LISTED_MODES {
            assert_eq!(display_mode(output), None);
        }
        assert_eq!(display_mode((3440, 1440)), Some((3440, 1440)));
        assert_eq!(display_mode((5120, 1440)), Some((5120, 1440)));
        assert_eq!(display_mode((7680, 2160)), Some((7680, 2160)));
        assert_eq!(display_mode((5120, 2160)), Some((5120, 2160)));
        assert_eq!(display_mode((2560, 1600)), Some((2560, 1600)));
        assert_eq!(display_mode((2880, 1800)), Some((2880, 1800)));
        assert_eq!(display_mode((3840, 2400)), Some((3840, 2400)));
    }

    #[test]
    fn each_listed_size_gets_a_back_buffer_budget() {
        // `hooks` `backbuffer_budget_for` (artix's): two buffers of the
        // output and two of the 4K UI plane, as our UI pool had them.
        use crate::hooks::backbuffer_budget_for as budget;
        assert_eq!(budget(3840, 2160), None);
        assert_eq!(budget(3440, 1440), Some(0x6A0_0000));
        assert_eq!(budget(5120, 1440), Some(0x7C0_0000));
        assert_eq!(budget(7680, 2160), Some(0xC00_0000));
        assert_eq!(budget(5120, 2160), Some(0x960_0000));
        assert_eq!(budget(2560, 1600), Some(0x620_0000));
    }
}
