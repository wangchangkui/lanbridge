//! One shared connection to the X server.

use std::sync::OnceLock;

use x11rb::connection::Connection;
use x11rb::rust_connection::RustConnection;

pub struct X {
    pub c: RustConnection,
    pub root: u32,
    pub atoms: Atoms,
}

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _NET_ACTIVE_WINDOW,
        _NET_CLIENT_LIST_STACKING,
        _NET_CLIENT_LIST,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_DOCK,
        UTF8_STRING,
    }
}

pub fn x() -> Option<&'static X> {
    static S: OnceLock<Option<X>> = OnceLock::new();
    S.get_or_init(|| {
        let (c, screen) = x11rb::connect(None).ok()?;
        let root = c.setup().roots[screen].root;
        let atoms = Atoms::new(&c).ok()?.reply().ok()?;
        Some(X { c, root, atoms })
    })
    .as_ref()
}
