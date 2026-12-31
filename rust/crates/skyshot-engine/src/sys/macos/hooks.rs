//! A listen-only event tap. It needs the Accessibility permission, so it keeps trying until
//! the user has given it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering::SeqCst};

use super::ffi::*;
use crate::hooks::{key, mouse, Kind};

const CONTROL_SHIFT: u64 = 0x40000 | 0x20000;

static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Reports events for as long as the app runs.
pub fn listen() {
    // Clicks 1-4, moves 5-7, keys 10-12, scroll 22, other buttons 25-27.
    let mask = [1, 2, 3, 4, 5, 6, 7, 10, 11, 12, 22, 25, 26, 27].iter().fold(0u64, |m, k| m | 1 << k);
    unsafe {
        let port = loop {
            if AXIsProcessTrusted() != 0 {
                let p = CGEventTapCreate(1, 0, 1, mask, on_event, std::ptr::null_mut());
                if !p.is_null() {
                    break p;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        };
        TAP.store(port as _, SeqCst);
        let source = CFMachPortCreateRunLoopSource(std::ptr::null(), port, 0);
        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopCommonModes);
        CGEventTapEnable(port, true);
        CFRunLoopRun();
    }
}

fn kind(code: u32) -> Kind {
    match code {
        53 => Kind::Esc,
        54..=56 | 58..=62 => Kind::Modifier,
        // Caps Lock, Fn, volume, and the Kana and Eisu keys on Japanese keyboards.
        57 | 63 | 72..=74 | 102 | 104 => Kind::Bystander,
        _ => Kind::Normal,
    }
}

unsafe extern "C" fn on_event(_: Ref, what: u32, e: Ref, _: *mut c_void) -> Ref {
    match what {
        // macOS switches a tap off if it was ever slow to answer.
        0xFFFF_FFFE | 0xFFFF_FFFF => CGEventTapEnable(TAP.load(SeqCst) as _, true),
        10 | 11 => {
            // Field 41 is the process that made the event up, 0 for real hardware.
            if CGEventGetIntegerValueField(e, 41) == 0 {
                let code = CGEventGetIntegerValueField(e, 9) as u32;
                key(code, what == 10, kind(code), || CGEventGetFlags(e) & CONTROL_SHIFT == CONTROL_SHIFT);
            }
        }
        12 => {}
        // The page still gliding after the fingers left the trackpad.
        22 if CGEventGetIntegerValueField(e, 123) != 0 => {}
        _ => {
            let p = CGEventGetLocation(e);
            mouse((p.x as i32, p.y as i32), matches!(what, 5..=7 | 27), CGEventGetIntegerValueField(e, 41) != 0);
        }
    }
    e
}
