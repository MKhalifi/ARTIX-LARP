//! Full Mouse & Keyboard support (`ARTIX_CONTROLS=auto|mnk|pad`), ported
//! from gamingwithhomie/artix (`6ad6d8778`, GPL-3.0-or-later). The keyboard
//! stand-in for a pad when `bindings.ini` (`mnk`, `ARTIX_MNK_BINDINGS`) is
//! not set; with it set, `mnk` has the keyboard and mouse and this is off.
//!
//! - Raw Input (`WM_INPUT`) mouse look mapped to the right analog stick
//! - Mouse buttons: LMB = Right Trigger (Shoot/Gas), RMB = Left Trigger (Aim/Brake),
//!   MMB = Right Stick Click, XButton1 = LB, XButton2 = RB
//! - Scroll wheel: up = D-pad Left, down = D-pad Right (`ARTIX_WHEEL_SCROLL_INVERT`)
//! - PC GTA keybinds, changed by `controls.ini` (`ARTIX_CONTROLS_INI`, else the
//!   folder above `artix.exe`'s, else `artix.exe`'s own)
//! - Cursor captured on a click in the window (in `mnk` mode, or `auto` before a
//!   pad has pressed anything); let go on focus loss, `F10`, `Alt+Tab`, or once a
//!   pad presses something (the keyboard and mouse no longer press the pad then)

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ControlsMode {
    Auto,
    Mnk,
    Pad,
}

pub(super) fn controls_mode() -> ControlsMode {
    static MODE: OnceLock<ControlsMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let v = std::env::var("ARTIX_CONTROLS")
            .or_else(|_| std::env::var("DARNER_CONTROLS"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match v.as_str() {
            "mnk" | "kbm" | "kb" | "mouse" | "keyboard" => ControlsMode::Mnk,
            "pad" | "controller" | "gamepad" => ControlsMode::Pad,
            _ => ControlsMode::Auto,
        }
    })
}

fn mnk_enabled() -> bool {
    controls_mode() != ControlsMode::Pad
}

static RAW_DX: AtomicI32 = AtomicI32::new(0);
static RAW_DY: AtomicI32 = AtomicI32::new(0);
static WHEEL_ACCUM: AtomicI32 = AtomicI32::new(0);
static MOUSE_BUTTONS: AtomicU32 = AtomicU32::new(0);
static CAPTURED: AtomicBool = AtomicBool::new(false);
/// The window raw input was last registered for.
static RAW_WINDOW: AtomicUsize = AtomicUsize::new(0);
static SENS_BITS: AtomicU32 = AtomicU32::new(0);
static INVERT_Y: AtomicBool = AtomicBool::new(false);
static WHEEL_INVERT: AtomicBool = AtomicBool::new(false);

const MB_LEFT: u32 = 1 << 0;
const MB_RIGHT: u32 = 1 << 1;
const MB_MIDDLE: u32 = 1 << 2;
const MB_X1: u32 = 1 << 3;
const MB_X2: u32 = 1 << 4;

struct Bindings {
    /// Virtual key -> pad button bit.
    buttons: Vec<(u8, u32)>,
    left_trigger_vk: u8,
    right_trigger_vk: u8,
    move_up: u8,
    move_down: u8,
    move_left: u8,
    move_right: u8,
}

fn parse_vk(name: &str) -> Option<u8> {
    let s = name.trim().to_ascii_uppercase();
    if s.len() == 1 {
        let b = s.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return Some(b);
        }
    }
    match s.as_str() {
        "SPACE" => Some(0x20),
        "SHIFT" | "LSHIFT" => Some(0x10),
        "CTRL" | "LCTRL" | "CONTROL" => Some(0x11),
        "ALT" | "LALT" => Some(0x12),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "ESC" | "ESCAPE" => Some(0x1B),
        "BACKSPACE" | "BACK" => Some(0x08),
        "UP" => Some(0x26),
        "DOWN" => Some(0x28),
        "LEFT" => Some(0x25),
        "RIGHT" => Some(0x27),
        "CAPSLOCK" | "CAPS" => Some(0x14),
        _ => None,
    }
}

/// `controls.ini`'s `key = value` lines (keys lowercased; `;` and `#` start a comment).
fn parse_ini(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| line.split([';', '#']).next().unwrap_or("").split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect()
}

fn load_config() -> &'static Bindings {
    static CONFIG: OnceLock<Bindings> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let mut custom: HashMap<String, String> = HashMap::new();
        if let Ok(exe) = std::env::current_exe() {
            // `ARTIX_CONTROLS_INI` (the path the gamingwithhomie launcher templates set) first.
            let candidates = [
                std::env::var_os("ARTIX_CONTROLS_INI").map(std::path::PathBuf::from),
                exe.parent()
                    .and_then(|p| p.parent())
                    .map(|r| r.join("controls.ini")),
                exe.parent().map(|p| p.join("controls.ini")),
            ];
            for path in candidates.into_iter().flatten() {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    tracing::info!(path = %path.display(), "loaded custom controls.ini");
                    custom = parse_ini(&text);
                    break;
                }
            }
        }
        let env = |name: &str| {
            std::env::var(format!("ARTIX_{name}"))
                .or_else(|_| std::env::var(format!("DARNER_{name}")))
        };
        let truthy = |v: &str| v == "1" || v.eq_ignore_ascii_case("true");

        // controls.ini over the environment.
        let sens = custom
            .get("sensitivity")
            .cloned()
            .or_else(|| env("MOUSE_SENS").ok())
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.05)
            .unwrap_or(1.0);
        let invert_y = custom.get("invert_y").map_or_else(
            || env("MOUSE_INVERT_Y").is_ok_and(|v| v.trim() == "1"),
            |v| truthy(v),
        );
        let wheel_inv = custom.get("wheel_invert").map_or_else(
            || env("WHEEL_SCROLL_INVERT").is_ok_and(|v| v.trim() == "1"),
            |v| truthy(v),
        );
        SENS_BITS.store(sens.to_bits(), Ordering::Relaxed);
        INVERT_Y.store(invert_y, Ordering::Relaxed);
        WHEEL_INVERT.store(wheel_inv, Ordering::Relaxed);

        let key_for = |name: &str, default: u8| -> u8 {
            custom
                .get(name)
                .and_then(|s| parse_vk(s))
                .unwrap_or(default)
        };

        // PC GTA keybinds (beside mouse look and the triggers).
        let buttons = vec![
            (key_for("menu", 0x1B), MENU),                  // Escape -> Start/Pause
            (key_for("pause", b'P'), MENU),                 // P -> Pause
            (key_for("view", b'V'), VIEW),                  // V -> Camera / View
            (key_for("map", b'M'), MENU),                   // M -> Menu
            (key_for("sprint", 0x10), A),                   // Shift -> A (Sprint / Handbrake)
            (key_for("confirm", 0x0D), A),                  // Enter -> A
            (key_for("jump", 0x20), X),                     // Space -> X (Jump / Handbrake)
            (key_for("reload", b'R'), B),                   // R -> B (Reload / Back)
            (key_for("cancel", 0x08), B),                   // Backspace -> B
            (key_for("enter_vehicle", b'F'), Y),            // F -> Y (Enter/Exit vehicle)
            (key_for("interact", b'E'), RIGHT),             // E -> D-pad Right (Interact)
            (key_for("weapon_wheel", 0x09), LEFT_SHOULDER), // Tab -> LB (Weapon Wheel)
            (key_for("cover", b'Q'), RIGHT_SHOULDER),       // Q -> RB (Cover)
            (key_for("crouch", 0x11), LEFT_STICK),          // Ctrl -> L3 (Crouch/Stealth)
            (key_for("look_behind", b'C'), RIGHT_STICK),    // C -> R3 (Look Behind)
            (key_for("dpad_up", 0x26), UP),
            (key_for("dpad_down", 0x28), DOWN),
            (key_for("dpad_left", 0x25), LEFT),
            (key_for("dpad_right", 0x27), RIGHT),
            (b'1', UP),    // Phone / D-pad Up
            (b'2', DOWN),  // Character wheel / D-pad Down
            (b'3', LEFT),  // D-pad Left
            (b'4', RIGHT), // D-pad Right
        ];

        Bindings {
            buttons,
            left_trigger_vk: key_for("aim_key", b'Z'),
            right_trigger_vk: key_for("shoot_key", b'X'),
            move_up: key_for("move_up", b'W'),
            move_down: key_for("move_down", b'S'),
            move_left: key_for("move_left", b'A'),
            move_right: key_for("move_right", b'D'),
        }
    })
}

pub(super) fn mouse_captured() -> bool {
    CAPTURED.load(Ordering::Relaxed)
}

/// Raw mouse input for `hwnd`, again each time the focus moves to another
/// of the process's windows (the title's, or the one the picture is shown in).
fn register_raw_mouse(hwnd: *mut c_void) {
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    // SAFETY: a plain query.
    let foreground = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    if foreground != hwnd || RAW_WINDOW.swap(hwnd as usize, Ordering::Relaxed) == hwnd as usize {
        return;
    }
    let _ = load_config();
    // The mouse (generic desktop page, usage 2), its messages to `hwnd`.
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: 0,
        hwndTarget: hwnd,
    };
    // SAFETY: one device entry for a window of this process, on its thread.
    if unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
        tracing::warn!("mouse: RegisterRawInputDevices failed");
    } else {
        tracing::info!("mouse: Raw Input registered for KB+M camera control");
    }
}

fn set_capture(hwnd: *mut c_void, capture: bool) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect, ShowCursor};
    if CAPTURED.swap(capture, Ordering::Relaxed) == capture {
        return;
    }
    // SAFETY: plain Win32 calls on the window's thread, with locals.
    unsafe {
        if capture {
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetClientRect(hwnd, &mut rc) != 0 {
                let mut tl = POINT {
                    x: rc.left,
                    y: rc.top,
                };
                let mut br = POINT {
                    x: rc.right,
                    y: rc.bottom,
                };
                ClientToScreen(hwnd, &mut tl);
                ClientToScreen(hwnd, &mut br);
                let clip = RECT {
                    left: tl.x,
                    top: tl.y,
                    right: br.x,
                    bottom: br.y,
                };
                ClipCursor(&clip);
            }
            while ShowCursor(0) >= 0 {}
            tracing::debug!("mouse: captured for camera look");
        } else {
            ClipCursor(std::ptr::null());
            while ShowCursor(1) < 0 {}
            MOUSE_BUTTONS.store(0, Ordering::Relaxed);
            RAW_DX.store(0, Ordering::Relaxed);
            RAW_DY.store(0, Ordering::Relaxed);
            tracing::debug!("mouse: released");
        }
    }
}

/// A window message (through `mnk::window_message`, only while `bindings.ini`
/// is off): true when it was taken (the click that captures the cursor).
pub(super) fn handle_window_message(
    hwnd: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> bool {
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    if !mnk_enabled() || hwnd.is_null() {
        return false;
    }
    register_raw_mouse(hwnd);
    let pad_used = super::HOST_PAD_USED.load(Ordering::Relaxed);
    // With a pad in the user's hands the mouse presses nothing: the cursor is theirs again.
    if pad_used && CAPTURED.load(Ordering::Relaxed) {
        set_capture(hwnd, false);
    }

    let x_bit = || match (wparam >> 16) as u16 {
        1 => MB_X1,
        2 => MB_X2,
        _ => 0,
    };
    match message {
        wm::WM_KILLFOCUS => set_capture(hwnd, false),
        wm::WM_ACTIVATE if (wparam & 0xFFFF) == 0 => set_capture(hwnd, false),
        wm::WM_LBUTTONDOWN => {
            if !CAPTURED.load(Ordering::Relaxed) && !pad_used {
                set_capture(hwnd, true);
                return true;
            }
            MOUSE_BUTTONS.fetch_or(MB_LEFT, Ordering::Relaxed);
        }
        wm::WM_LBUTTONUP => _ = MOUSE_BUTTONS.fetch_and(!MB_LEFT, Ordering::Relaxed),
        wm::WM_RBUTTONDOWN => _ = MOUSE_BUTTONS.fetch_or(MB_RIGHT, Ordering::Relaxed),
        wm::WM_RBUTTONUP => _ = MOUSE_BUTTONS.fetch_and(!MB_RIGHT, Ordering::Relaxed),
        wm::WM_MBUTTONDOWN => _ = MOUSE_BUTTONS.fetch_or(MB_MIDDLE, Ordering::Relaxed),
        wm::WM_MBUTTONUP => _ = MOUSE_BUTTONS.fetch_and(!MB_MIDDLE, Ordering::Relaxed),
        wm::WM_XBUTTONDOWN => _ = MOUSE_BUTTONS.fetch_or(x_bit(), Ordering::Relaxed),
        wm::WM_XBUTTONUP => _ = MOUSE_BUTTONS.fetch_and(!x_bit(), Ordering::Relaxed),
        wm::WM_MOUSEWHEEL if CAPTURED.load(Ordering::Relaxed) => {
            let delta = i32::from((wparam >> 16) as u16 as i16);
            let signed = if WHEEL_INVERT.load(Ordering::Relaxed) {
                -delta
            } else {
                delta
            };
            WHEEL_ACCUM.fetch_add(signed, Ordering::Relaxed);
        }
        // F10 (artix's settings menu) gives the cursor back.
        wm::WM_KEYDOWN if wparam == 0x79 => set_capture(hwnd, false),
        wm::WM_INPUT if CAPTURED.load(Ordering::Relaxed) => {
            let mut raw = std::mem::MaybeUninit::<RAWINPUT>::zeroed();
            let mut size = size_of::<RAWINPUT>() as u32;
            // SAFETY: a buffer of a whole RAWINPUT, its size given.
            let got = unsafe {
                GetRawInputData(
                    lparam as HRAWINPUT,
                    RID_INPUT,
                    raw.as_mut_ptr().cast(),
                    &mut size,
                    size_of::<RAWINPUTHEADER>() as u32,
                )
            };
            if got != u32::MAX {
                // SAFETY: zeroed, then filled by the system.
                let raw = unsafe { raw.assume_init() };
                if raw.header.dwType == RIM_TYPEMOUSE {
                    // SAFETY: a mouse's input.
                    let m = unsafe { &raw.data.mouse };
                    // Relative motion only.
                    if (m.usFlags & 1) == 0 {
                        RAW_DX.fetch_add(m.lLastX, Ordering::Relaxed);
                        RAW_DY.fetch_add(m.lLastY, Ordering::Relaxed);
                    }
                }
            }
        }
        _ => {}
    }
    false
}

/// The pad as the keyboard and mouse press it, when `ARTIX_CONTROLS=mnk` or the
/// mouse is captured (`fallback`).
pub(super) fn mnk_pad(keys: &[KeyState]) -> PadState {
    let cfg = load_config();
    let on = |vk: u8| -> f32 {
        if keys.iter().any(|k| k.virtual_key == vk) {
            1.0
        } else {
            0.0
        }
    };

    let mut buttons = cfg
        .buttons
        .iter()
        .filter(|(vk, _)| on(*vk) != 0.0)
        .fold(0u32, |all, (_, bit)| all | bit);

    let mb = if CAPTURED.load(Ordering::Relaxed) {
        MOUSE_BUTTONS.load(Ordering::Relaxed)
    } else {
        0
    };
    if mb & MB_MIDDLE != 0 {
        buttons |= RIGHT_STICK;
    }
    if mb & MB_X1 != 0 {
        buttons |= LEFT_SHOULDER;
    }
    if mb & MB_X2 != 0 {
        buttons |= RIGHT_SHOULDER;
    }

    let wheel = WHEEL_ACCUM.swap(0, Ordering::Relaxed);
    if wheel > 0 {
        buttons |= LEFT;
    } else if wheel < 0 {
        buttons |= RIGHT;
    }

    let left_trigger = if mb & MB_RIGHT != 0 {
        1.0
    } else {
        on(cfg.left_trigger_vk)
    };
    let right_trigger = if mb & MB_LEFT != 0 {
        1.0
    } else {
        on(cfg.right_trigger_vk)
    };

    let dx = RAW_DX.swap(0, Ordering::Relaxed) as f32;
    let dy = RAW_DY.swap(0, Ordering::Relaxed) as f32;
    let sens = f32::from_bits(SENS_BITS.load(Ordering::Relaxed)).max(0.05);
    // Raw mouse counts per poll to [-1, 1] stick deflection.
    let scale = 0.045 * sens;
    let mut rx = (dx * scale).clamp(-1.0, 1.0);
    let y_sign = if INVERT_Y.load(Ordering::Relaxed) {
        1.0
    } else {
        -1.0
    };
    let mut ry = (dy * scale * y_sign).clamp(-1.0, 1.0);

    // I/J/K/L as the right stick while the mouse is still.
    if rx == 0.0 {
        rx = on(b'L') - on(b'J');
    }
    if ry == 0.0 {
        ry = on(b'I') - on(b'K');
    }

    PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x: on(cfg.move_right) - on(cfg.move_left),
        left_y: on(cfg.move_up) - on(cfg.move_down),
        right_x: rx,
        right_y: ry,
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_ini, parse_vk};

    #[test]
    fn ini_lines_and_keys() {
        let ini = parse_ini("[x]\nSprint = Shift ; run\n# all comment\njump=space\nbad line\n");
        assert_eq!(ini.get("sprint").map(String::as_str), Some("Shift"));
        assert_eq!(ini.get("jump").and_then(|v| parse_vk(v)), Some(0x20));
        assert_eq!(ini.len(), 2);
        assert_eq!(parse_vk("f"), Some(b'F'));
        assert_eq!(parse_vk("Mouse1"), None);
    }
}
