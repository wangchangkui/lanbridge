//! Raw input events. Each one names the device it came from, and events made up by programs,
//! SkyShot included, come from X's own XTEST devices.

use x11rb::connection::Connection;
use x11rb::protocol::xinput::{ConnectionExt as _, Device, EventMask, XIEventMask};
use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask};
use x11rb::protocol::Event;

use super::input::Keymap;
use crate::hooks::{key, mouse, Kind};

/// Reports events for as long as the app runs.
pub fn listen() {
    if let Err(e) = watch() {
        eprintln!("SkyShot can't notice you taking over: {e}");
    }
}

fn watch() -> Result<(), Box<dyn std::error::Error>> {
    // Its own connection, so nobody else's replies wait behind these events.
    let (c, screen) = x11rb::connect(None)?;
    let root = c.setup().roots[screen].root;
    c.xinput_xi_query_version(2, 2)?.reply()?;
    let fake: Vec<u16> = c
        .xinput_xi_query_device(Device::ALL)?
        .reply()?
        .infos
        .iter()
        .filter(|d| String::from_utf8_lossy(&d.name).contains("XTEST"))
        .map(|d| d.deviceid)
        .collect();
    let mask = XIEventMask::RAW_KEY_PRESS
        | XIEventMask::RAW_KEY_RELEASE
        | XIEventMask::RAW_BUTTON_PRESS
        | XIEventMask::RAW_MOTION;
    c.xinput_xi_select_events(root, &[EventMask { deviceid: Device::ALL_MASTER.into(), mask: vec![mask] }])?.check()?;
    let map = Keymap::load().ok();
    let at = || c.query_pointer(root).ok().and_then(|p| p.reply().ok());
    loop {
        match c.wait_for_event()? {
            Event::XinputRawMotion(e) => {
                if let Some(p) = at() {
                    mouse((p.root_x as i32, p.root_y as i32), true, fake.contains(&e.sourceid));
                }
            }
            Event::XinputRawButtonPress(e) => {
                if let Some(p) = at() {
                    mouse((p.root_x as i32, p.root_y as i32), false, fake.contains(&e.sourceid));
                }
            }
            Event::XinputRawKeyPress(e) if !fake.contains(&e.sourceid) => {
                let sym = map.as_ref().map_or(0, |m| m.sym(e.detail as u8));
                key(e.detail, true, kind(sym), || {
                    at().is_some_and(|p| {
                        let m = u16::from(p.mask);
                        m & u16::from(KeyButMask::CONTROL) != 0 && m & u16::from(KeyButMask::SHIFT) != 0
                    })
                });
            }
            Event::XinputRawKeyRelease(e) if !fake.contains(&e.sourceid) => key(e.detail, false, Kind::Normal, || false),
            _ => {}
        }
    }
}

fn kind(sym: u32) -> Kind {
    match sym {
        0xff1b => Kind::Esc,
        0xffe1..=0xffe4 | 0xffe7..=0xffee | 0xfe03 => Kind::Modifier,
        // Locks, volume and media, and the keys input methods use.
        0xffe5 | 0xffe6 | 0xff7f | 0xff14 | 0xff20..=0xff3f | 0xfe08..=0xfe0f | 0x1008_ff00..=0x1008_ffff => Kind::Bystander,
        _ => Kind::Normal,
    }
}
