//! Low-level mouse and keyboard hooks.

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::hooks::{key, mouse, Kind};

/// Reports events for as long as the app runs.
pub fn listen() {
    unsafe {
        let _m = SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), None, 0);
        let _k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), None, 0);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            DispatchMessageW(&msg);
        }
    }
}

/// Input-method switches (which some keyboards report as held forever), locks, volume and
/// media, and gamepad buttons.
fn kind(vk: u32) -> Kind {
    match vk {
        0x1B => Kind::Esc,
        0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5 => Kind::Modifier,
        0x14..=0x1A | 0x1C..=0x1F | 0x90 | 0x91 | 0xA6..=0xB7 | 0xC3..=0xDA | 0xE5 | 0xE7 | 0xF0..=0xFF => Kind::Bystander,
        _ => Kind::Normal,
    }
}

unsafe extern "system" fn on_mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let m = &*(l.0 as *const MSLLHOOKSTRUCT);
        mouse((m.pt.x, m.pt.y), w.0 as u32 == WM_MOUSEMOVE, m.flags & LLMHF_INJECTED != 0);
    }
    CallNextHookEx(None, code, w, l)
}

unsafe extern "system" fn on_key(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
    if code >= 0 && !k.flags.contains(LLKHF_INJECTED) {
        let down = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        key(k.vkCode, down, kind(k.vkCode), || GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 && GetAsyncKeyState(VK_SHIFT.0 as i32) < 0);
    }
    CallNextHookEx(None, code, w, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_method_and_volume_keys_are_ignored() {
        for vk in [0x15, 0x19, 0xAD, 0xE5, 0xFF] {
            assert_eq!(kind(vk), Kind::Bystander);
        }
        for vk in [0x0D, 0x41, 0x20, 0x70] {
            assert_eq!(kind(vk), Kind::Normal);
        }
        assert_eq!(kind(0x1B), Kind::Esc);
    }
}
