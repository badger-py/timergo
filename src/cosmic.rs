//! COSMIC ignores the usual always-on-top requests, but can pin a window above the others
//! ("sticky") through its own Wayland protocol. That works for X11 windows too.

use std::{
    ffi::OsStr,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};
use wayland_client::{
    event_created_child,
    globals::{registry_queue_init, GlobalListContents},
    protocol::wl_registry::WlRegistry,
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};

use info::{
    zcosmic_toplevel_handle_v1::{self, ZcosmicToplevelHandleV1},
    zcosmic_toplevel_info_v1::ZcosmicToplevelInfoV1,
};
use management::zcosmic_toplevel_manager_v1::ZcosmicToplevelManagerV1;

#[allow(warnings, clippy::all)]
mod workspace {
    use wayland_client::{self, protocol::*};
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cosmic-workspace-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cosmic-workspace-unstable-v1.xml");
}

#[allow(warnings, clippy::all)]
mod info {
    use super::workspace::*;
    use wayland_client::{self, protocol::*};
    use wayland_protocols::ext::{foreign_toplevel_list::v1::client::*, workspace::v1::client::*};
    pub mod __interfaces {
        use super::super::workspace::__interfaces::*;
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::ext::{
            foreign_toplevel_list::v1::client::__interfaces::*,
            workspace::v1::client::__interfaces::*,
        };
        wayland_scanner::generate_interfaces!("protocols/cosmic-toplevel-info-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cosmic-toplevel-info-unstable-v1.xml");
}

#[allow(warnings, clippy::all)]
mod management {
    use super::{info::*, workspace::*};
    use wayland_client::{self, protocol::*};
    use wayland_protocols::ext::workspace::v1::client::*;
    pub mod __interfaces {
        use super::super::{info::__interfaces::*, workspace::__interfaces::*};
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::ext::workspace::v1::client::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "protocols/cosmic-toplevel-management-unstable-v1.xml"
        );
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cosmic-toplevel-management-unstable-v1.xml");
}

/// Starts a thread that pins (true) or unpins (false) timergo's windows as it is told to.
/// `display` is the value of WAYLAND_DISPLAY.
pub fn pinner(display: &OsStr) -> mpsc::Sender<bool> {
    // joining an absolute path replaces the directory, as Wayland expects
    let dir = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default();
    let socket = PathBuf::from(dir).join(display);
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for on in receiver {
            if let Err(e) = pin(&socket, on) {
                eprintln!("cannot change whether the window stays on top: {e}");
            }
        }
    });
    sender
}

fn pin(socket: &Path, on: bool) -> Result<(), Box<dyn std::error::Error>> {
    // a new connection each time: an idle one would pile up unread events
    let connection = Connection::from_socket(UnixStream::connect(socket)?)?;
    let (globals, mut queue) = registry_queue_init::<Windows>(&connection)?;
    let handle = queue.handle();
    let info: ZcosmicToplevelInfoV1 = globals.bind(&handle, 2..=2, ())?;
    let manager: ZcosmicToplevelManagerV1 = globals.bind(&handle, 3..=3, ())?;
    let _list: ExtForeignToplevelListV1 = globals.bind(&handle, 1..=1, ())?;
    let mut windows = Windows::default();
    // COSMIC ignores requests for a window that is still opening, so repeat until it reports
    // the change
    for _ in 0..30 {
        queue.roundtrip(&mut windows)?;
        for window in windows.found.drain(..) {
            let window = info.get_cosmic_toplevel(&window, &handle, ());
            windows.pinned.push((window, None));
        }
        if !windows.pinned.is_empty() && windows.pinned.iter().all(|w| w.1 == Some(on)) {
            return Ok(());
        }
        for (window, _) in &windows.pinned {
            if on {
                manager.set_sticky(window);
            } else {
                manager.unset_sticky(window);
            }
        }
        connection.flush()?;
        thread::sleep(Duration::from_millis(100));
    }
    Err("no confirmation from COSMIC".into())
}

/// The windows that belong to timergo.
#[derive(Default)]
struct Windows {
    found: Vec<ExtForeignToplevelHandleV1>,
    pinned: Vec<(ZcosmicToplevelHandleV1, Option<bool>)>, // None until COSMIC reports it
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for Windows {
    fn event(
        state: &mut Self,
        window: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_handle_v1::Event::AppId { app_id } = event {
            if app_id == "timergo" && !state.found.contains(window) {
                state.found.push(window.clone());
            }
        }
    }
}

impl Dispatch<ZcosmicToplevelHandleV1, ()> for Windows {
    fn event(
        state: &mut Self,
        window: &ZcosmicToplevelHandleV1,
        event: zcosmic_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zcosmic_toplevel_handle_v1::Event::State { state: flags } = event {
            let sticky = zcosmic_toplevel_handle_v1::State::Sticky as u32;
            let pinned = flags
                .chunks_exact(4)
                .any(|f| f == sticky.to_ne_bytes().as_slice());
            for w in state.pinned.iter_mut().filter(|w| w.0 == *window) {
                w.1 = Some(pinned);
            }
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for Windows {
    fn event(
        _: &mut Self,
        _: &ExtForeignToplevelListV1,
        _: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }

    event_created_child!(Windows, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

/// Events that do not matter here.
macro_rules! ignore {
    ($($proxy:ty: $data:ty),*) => {$(
        impl Dispatch<$proxy, $data> for Windows {
            fn event(
                _: &mut Self,
                _: &$proxy,
                _: <$proxy as Proxy>::Event,
                _: &$data,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}
ignore!(
    WlRegistry: GlobalListContents,
    ZcosmicToplevelInfoV1: (),
    ZcosmicToplevelManagerV1: ()
);
