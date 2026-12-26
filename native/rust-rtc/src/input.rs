#[cfg(windows)]
use crate::capture::MonitorDescriptor;
#[cfg(windows)]
use serde_json::Value;

#[cfg(windows)]
mod win_input {
    use super::{MonitorDescriptor, Value};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    fn map_key_to_vk(raw: &str) -> Option<u16> {
        let k = raw.to_ascii_lowercase();
        let vk: u16 = match k.as_str() {
            "backspace" => VK_BACK.0,
            "tab" => VK_TAB.0,
            "enter" | "return" => VK_RETURN.0,
            "shift" => VK_SHIFT.0,
            "control" | "ctrl" => VK_CONTROL.0,
            "alt" => VK_MENU.0,
            "pause" => VK_PAUSE.0,
            "capslock" => VK_CAPITAL.0,
            "escape" | "esc" => VK_ESCAPE.0,
            " " | "space" => VK_SPACE.0,
            "pageup" => VK_PRIOR.0,
            "pagedown" => VK_NEXT.0,
            "end" => VK_END.0,
            "home" => VK_HOME.0,
            "arrowleft" | "left" => VK_LEFT.0,
            "arrowup" | "up" => VK_UP.0,
            "arrowright" | "right" => VK_RIGHT.0,
            "arrowdown" | "down" => VK_DOWN.0,
            "insert" => VK_INSERT.0,
            "delete" | "del" => VK_DELETE.0,
            "meta" | "win" | "os" => VK_LWIN.0,
            "f1" => VK_F1.0,
            "f2" => VK_F2.0,
            "f3" => VK_F3.0,
            "f4" => VK_F4.0,
            "f5" => VK_F5.0,
            "f6" => VK_F6.0,
            "f7" => VK_F7.0,
            "f8" => VK_F8.0,
            "f9" => VK_F9.0,
            "f10" => VK_F10.0,
            "f11" => VK_F11.0,
            "f12" => VK_F12.0,
            ";" => VK_OEM_1.0,
            "=" => VK_OEM_PLUS.0,
            "," => VK_OEM_COMMA.0,
            "-" => VK_OEM_MINUS.0,
            "." => VK_OEM_PERIOD.0,
            "/" => VK_OEM_2.0,
            "`" => VK_OEM_3.0,
            "[" => VK_OEM_4.0,
            "\\" => VK_OEM_5.0,
            "]" => VK_OEM_6.0,
            "'" => VK_OEM_7.0,
            _ => {
                if k.len() == 1 {
                    let b = k.as_bytes()[0];
                    if b.is_ascii_digit() {
                        b as u16
                    } else if b.is_ascii_lowercase() {
                        (b - b'a' + b'A') as u16
                    } else {
                        return None;
                    }
                } else {
                    return None;
                }
            }
        };
        Some(vk)
    }

    fn is_extended_vk(vk: u16) -> bool {
        matches!(
            VIRTUAL_KEY(vk),
            VK_PRIOR
                | VK_NEXT
                | VK_END
                | VK_HOME
                | VK_LEFT
                | VK_UP
                | VK_RIGHT
                | VK_DOWN
                | VK_INSERT
                | VK_DELETE
                | VK_LWIN
                | VK_RWIN
        )
    }

    fn send_vk_sequence(seq: &[(u16, bool)]) {
        if seq.is_empty() {
            return;
        }
        unsafe {
            let mut inputs = Vec::with_capacity(seq.len());
            for &(vk, is_up) in seq {
                let mut flags = if is_up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
                if is_extended_vk(vk) {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                let scan = (MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) & 0xFF) as u16;
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: scan,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn inject_mouse(mon: &MonitorDescriptor, msg: &Value) {
        let action = msg.get("a").and_then(|v| v.as_str()).unwrap_or("");
        let nx = msg
            .get("x")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.5)
            .clamp(0.0, 1.0);
        let ny = msg
            .get("y")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.5)
            .clamp(0.0, 1.0);
        let btn = msg.get("b").and_then(|v| v.as_str()).unwrap_or("left");

        let sx = mon.x + (nx * ((mon.w.saturating_sub(1)).max(1) as f64)).round() as i32;
        let sy = mon.y + (ny * ((mon.h.saturating_sub(1)).max(1) as f64)).round() as i32;

        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2);

            let abs_x = (((sx - vx) as f64) * 65535.0 / ((vw - 1) as f64)).round() as i32;
            let abs_y = (((sy - vy) as f64) * 65535.0 / ((vh - 1) as f64)).round() as i32;
            let base_move = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

            let (down_flag, up_flag) = match btn {
                "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            };

            let mut inputs: Vec<INPUT> = Vec::with_capacity(4);
            let push_mi = |list: &mut Vec<INPUT>, dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS| {
                list.push(INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx,
                            dy,
                            mouseData: data,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            };

            match action {
                "move" => push_mi(&mut inputs, abs_x, abs_y, 0, base_move),
                "down" => push_mi(&mut inputs, abs_x, abs_y, 0, base_move | down_flag),
                "up" => push_mi(&mut inputs, abs_x, abs_y, 0, base_move | up_flag),
                "click" => {
                    push_mi(&mut inputs, abs_x, abs_y, 0, base_move | down_flag);
                    push_mi(&mut inputs, abs_x, abs_y, 0, base_move | up_flag);
                }
                "dblclick" => {
                    push_mi(&mut inputs, abs_x, abs_y, 0, base_move | down_flag);
                    push_mi(&mut inputs, abs_x, abs_y, 0, base_move | up_flag);
                    push_mi(&mut inputs, abs_x, abs_y, 0, base_move | down_flag);
                    push_mi(&mut inputs, abs_x, abs_y, 0, base_move | up_flag);
                }
                "wheel" => {
                    let dy = msg.get("dy").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    let dx = msg.get("dx").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    push_mi(&mut inputs, abs_x, abs_y, 0, base_move);
                    if dy != 0 {
                        push_mi(&mut inputs, 0, 0, dy as u32, MOUSEEVENTF_WHEEL);
                    }
                    if dx != 0 {
                        push_mi(&mut inputs, 0, 0, dx as u32, MOUSEEVENTF_HWHEEL);
                    }
                }
                _ => {}
            }

            if !inputs.is_empty() {
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    pub fn inject_text(text: &str) {
        if text.is_empty() {
            return;
        }
        unsafe {
            let mut inputs: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
            for unit in text.encode_utf16() {
                if unit == 0x000D {
                    continue;
                }
                if unit == 0x000A {
                    inputs.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_RETURN,
                                wScan: 0,
                                dwFlags: KEYBD_EVENT_FLAGS(0),
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                    inputs.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VK_RETURN,
                                wScan: 0,
                                dwFlags: KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                } else {
                    inputs.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VIRTUAL_KEY(0),
                                wScan: unit,
                                dwFlags: KEYEVENTF_UNICODE,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                    inputs.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VIRTUAL_KEY(0),
                                wScan: unit,
                                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                }
            }
            if !inputs.is_empty() {
                let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            }
        }
    }

    pub fn inject_key(msg: &Value) {
        let action = msg.get("a").and_then(|v| v.as_str()).unwrap_or("tap");
        let key_raw = msg.get("k").and_then(|v| v.as_str()).unwrap_or("");
        let mods: Vec<String> = msg
            .get("mods")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_ascii_lowercase()))
                    .collect()
            })
            .unwrap_or_default();

        if mods.is_empty() && key_raw.chars().count() == 1 && (action == "tap" || action == "down") {
            let ch = key_raw.chars().next().unwrap();
            if !ch.is_control() && ch != ' ' {
                inject_text(key_raw);
                return;
            }
        }

        let Some(vk) = map_key_to_vk(key_raw) else {
            return;
        };

        let mut mod_vks = Vec::new();
        for m in &mods {
            if let Some(mvk) = map_key_to_vk(m) {
                if mvk != vk && !mod_vks.contains(&mvk) {
                    mod_vks.push(mvk);
                }
            }
        }

        let mut seq = Vec::new();
        match action {
            "down" => seq.push((vk, false)),
            "up" => seq.push((vk, true)),
            _ => {
                for &mvk in &mod_vks {
                    seq.push((mvk, false));
                }
                seq.push((vk, false));
                seq.push((vk, true));
                for &mvk in mod_vks.iter().rev() {
                    seq.push((mvk, true));
                }
            }
        }
        send_vk_sequence(&seq);
    }

    pub fn inject_hotkey(id: &str) {
        let hid = id.to_ascii_lowercase();
        let combos: &[u16] = match hid.as_str() {
            "win" => &[VK_LWIN.0],
            "alt_tab" => &[VK_MENU.0, VK_TAB.0],
            "win_d" => &[VK_LWIN.0, b'D' as u16],
            "task_mgr" => &[VK_CONTROL.0, VK_SHIFT.0, VK_ESCAPE.0],
            "ctrl_c" => &[VK_CONTROL.0, b'C' as u16],
            "ctrl_v" => &[VK_CONTROL.0, b'V' as u16],
            "ctrl_x" => &[VK_CONTROL.0, b'X' as u16],
            "ctrl_z" => &[VK_CONTROL.0, b'Z' as u16],
            "ctrl_a" => &[VK_CONTROL.0, b'A' as u16],
            "alt_f4" => &[VK_MENU.0, VK_F4.0],
            "esc" => &[VK_ESCAPE.0],
            _ => return,
        };
        let mut seq = Vec::with_capacity(combos.len() * 2);
        for &vk in combos {
            seq.push((vk, false));
        }
        for &vk in combos.iter().rev() {
            seq.push((vk, true));
        }
        send_vk_sequence(&seq);
    }
}

#[cfg(windows)]
pub use win_input::{inject_hotkey, inject_key, inject_mouse, inject_text};
