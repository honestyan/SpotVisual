//! Keep the screen on while music plays, through the desktop's own
//! idle-inhibit services. Nothing in the system settings changes: the desktop
//! drops the request when it is released or when SpotVisual exits.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, Value};

const REASON: &str = "Lyrics visualizer is playing";

/// Dropping this releases the screen.
#[derive(Clone)]
pub struct KeepAwake(Sender<bool>);

enum Held {
    ScreenSaver(Proxy<'static>, u32),
    Portal(Proxy<'static>),
}

impl KeepAwake {
    pub fn start() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || run(Connection::session, rx));
        Self(tx)
    }

    /// Asks nobody (tests).
    pub fn disconnected() -> Self {
        Self(std::sync::mpsc::channel().0)
    }

    /// Never blocks: the D-Bus calls run on their own thread.
    pub fn set(&self, on: bool) {
        let _ = self.0.send(on);
    }
}

fn run(connect: impl Fn() -> zbus::Result<Connection>, rx: Receiver<bool>) {
    let mut held: Option<Held> = None;
    for on in rx {
        if on == held.is_some() {
            continue;
        }
        let done = if on {
            connect().and_then(|c| inhibit(&c)).map(|h| held = Some(h))
        } else {
            held.take().map_or(Ok(()), release)
        };
        match done {
            Ok(()) => tracing::info!(on, "keep the screen awake"),
            Err(e) => tracing::warn!("could not keep the screen awake: {e}"),
        }
    }
    let _ = held.take().map(release);
}

/// The freedesktop screen saver service (GNOME, KDE, Xfce, Cinnamon), else
/// the desktop portal (other Wayland desktops, Flatpak).
fn inhibit(conn: &Connection) -> zbus::Result<Held> {
    let saver = Proxy::new(
        conn,
        "org.freedesktop.ScreenSaver",
        "/org/freedesktop/ScreenSaver",
        "org.freedesktop.ScreenSaver",
    )?;
    if let Ok(cookie) = saver.call::<_, _, u32>("Inhibit", &("SpotVisual", REASON)) {
        return Ok(Held::ScreenSaver(saver, cookie));
    }
    let portal = Proxy::new(
        conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Inhibit",
    )?;
    const IDLE: u32 = 8;
    let options = HashMap::from([("reason", Value::from(REASON))]);
    let request: OwnedObjectPath = portal.call("Inhibit", &("", IDLE, options))?;
    Proxy::new(
        conn,
        "org.freedesktop.portal.Desktop",
        request,
        "org.freedesktop.portal.Request",
    )
    .map(Held::Portal)
}

fn release(held: Held) -> zbus::Result<()> {
    match held {
        Held::ScreenSaver(p, cookie) => p.call("UnInhibit", &(cookie,)),
        Held::Portal(p) => p.call("Close", &()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Saver(Arc<Mutex<Vec<String>>>);

    #[zbus::interface(name = "org.freedesktop.ScreenSaver")]
    impl Saver {
        fn inhibit(&self, app: String, _reason: String) -> u32 {
            self.0.lock().unwrap().push(format!("on {app}"));
            7
        }
        fn un_inhibit(&self, cookie: u32) {
            self.0.lock().unwrap().push(format!("off {cookie}"));
        }
    }

    #[test]
    fn asks_once_and_always_releases() {
        let Some(bus) = crate::mpris::test_bus() else {
            eprintln!("dbus-daemon not found; skipped");
            return;
        };
        let connect = || zbus::blocking::connection::Builder::address(bus.address.as_str());
        let saver = Saver::default();
        let _service = connect()
            .unwrap()
            .name("org.freedesktop.ScreenSaver")
            .unwrap()
            .serve_at("/org/freedesktop/ScreenSaver", saver.clone())
            .unwrap()
            .build()
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        for on in [false, true, true, false, true] {
            tx.send(on).unwrap();
        }
        drop(tx); // the app exits while it holds the screen
        run(|| connect()?.build(), rx);
        assert_eq!(
            *saver.0.lock().unwrap(),
            ["on SpotVisual", "off 7", "on SpotVisual", "off 7"]
        );
    }
}
