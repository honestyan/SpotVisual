//! Keep the screen on while music plays, through the system's own service for
//! it. Nothing in the system settings changes: the request ends when it is
//! released or when SpotVisual exits.

use std::fmt::Display;
use std::sync::mpsc::{Receiver, Sender};

/// Dropping this releases the screen.
#[derive(Clone)]
pub struct KeepAwake(Sender<bool>);

impl KeepAwake {
    pub fn start() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || run(os::inhibit, os::release, rx));
        Self(tx)
    }

    /// Asks nobody (tests).
    pub fn disconnected() -> Self {
        Self(std::sync::mpsc::channel().0)
    }

    /// Never blocks: the system calls run on their own thread.
    pub fn set(&self, on: bool) {
        let _ = self.0.send(on);
    }
}

fn run<H, E: Display>(
    inhibit: impl Fn() -> Result<H, E>,
    release: impl Fn(H) -> Result<(), E>,
    rx: Receiver<bool>,
) {
    let mut held: Option<H> = None;
    for on in rx {
        if on == held.is_some() {
            continue;
        }
        let done = if on {
            inhibit().map(|h| held = Some(h))
        } else {
            held.take().map_or(Ok(()), &release)
        };
        match done {
            Ok(()) => tracing::info!(on, "keep the screen awake"),
            Err(e) => tracing::warn!("could not keep the screen awake: {e}"),
        }
    }
    let _ = held.take().map(release);
}

#[cfg(not(any(windows, target_os = "macos")))]
mod os {
    use std::collections::HashMap;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, Value};

    const REASON: &str = "Lyrics visualizer is playing";

    pub enum Held {
        ScreenSaver(Proxy<'static>, u32),
        Portal(Proxy<'static>),
    }

    pub fn inhibit() -> zbus::Result<Held> {
        inhibit_on(&Connection::session()?)
    }

    /// The freedesktop screen saver service (GNOME, KDE, Xfce, Cinnamon), else
    /// the desktop portal (other Wayland desktops, Flatpak).
    pub fn inhibit_on(conn: &Connection) -> zbus::Result<Held> {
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

    pub fn release(held: Held) -> zbus::Result<()> {
        match held {
            Held::ScreenSaver(p, cookie) => p.call("UnInhibit", &(cookie,)),
            Held::Portal(p) => p.call("Close", &()),
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::io;
    use std::process::{Child, Command};

    /// The system's own tool; `-w` ends it with SpotVisual.
    pub fn inhibit() -> io::Result<Child> {
        Command::new("/usr/bin/caffeinate")
            .args(["-d", "-w", &std::process::id().to_string()])
            .spawn()
    }

    pub fn release(mut held: Child) -> io::Result<()> {
        held.kill()?;
        held.wait().map(drop)
    }
}

#[cfg(windows)]
mod os {
    use std::io;

    const CONTINUOUS: u32 = 0x8000_0000;
    const DISPLAY_REQUIRED: u32 = 0x2;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetThreadExecutionState(flags: u32) -> u32;
    }

    /// Belongs to the calling thread, which here lives as long as the app.
    fn set(flags: u32) -> io::Result<()> {
        // SAFETY: takes flags by value and has no other requirements.
        match unsafe { SetThreadExecutionState(flags) } {
            0 => Err(io::Error::other("SetThreadExecutionState failed")),
            _ => Ok(()),
        }
    }

    pub fn inhibit() -> io::Result<()> {
        set(CONTINUOUS | DISPLAY_REQUIRED)
    }

    pub fn release((): ()) -> io::Result<()> {
        set(CONTINUOUS)
    }
}

#[cfg(all(test, not(any(windows, target_os = "macos"))))]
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
        run(|| os::inhibit_on(&connect()?.build()?), os::release, rx);
        assert_eq!(
            *saver.0.lock().unwrap(),
            ["on SpotVisual", "off 7", "on SpotVisual", "off 7"]
        );
    }
}
