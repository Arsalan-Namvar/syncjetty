//! Desktop adapters consume live engine mounts, never a second account store.
use crate::Engine;
use gtk::{gio, glib};
use gio::prelude::*;
use glib::variant::ToVariant;
use std::{path::PathBuf, time::{Duration, Instant}};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountedDrive {
    pub account_id: String,
    pub email: String,
    /// Opaque engine-session identity; unlike a kernel mount ID, never reused on remount.
    pub mount_id: u64,
    pub root_uri: String,
    pub icon: String,
}

const PATH: &str = "/io/github/syncjetty/Drives";
const INTERFACE: &str = "io.github.syncjetty.Drives1";
const XML: &str = "<node><interface name='io.github.syncjetty.Drives1'>
<method name='ListMounts'><arg type='a(sstss)' direction='out'/></method>
<method name='Unmount'><arg type='s' direction='in'/><arg type='t' direction='in'/></method>
</interface></node>";

fn bus_name() -> String {
    crate::notifications::surface_name().replacen(".Settings.", ".Drives.", 1)
}

fn module_available() -> bool {
    let mut directories = vec![PathBuf::from("/usr/lib/gio/modules")];
    if let Some(paths) = std::env::var_os("GIO_EXTRA_MODULES") {
        directories.extend(std::env::split_paths(&paths));
    }
    directories.iter().any(|directory| directory.join("libsyncjetty-gio.so").is_file())
}

pub(crate) struct Service {
    cancel: gio::Cancellable,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Service { fn drop(&mut self) { self.cancel.cancel(); } }
impl Service {
    pub(crate) fn start(engine: Engine) -> Self {
        let cancel = gio::Cancellable::new();
        let stop = cancel.clone();
        let runtime = tokio::runtime::Handle::current();
        let worker = std::thread::spawn(move || {
            let context = glib::MainContext::new();
            if context.with_thread_default(|| {
                let mut next_retry = Instant::now();
                while !stop.is_cancelled() {
                    if Instant::now() < next_retry {
                        while context.pending() { context.iteration(false); }
                        std::thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    next_retry = Instant::now() + Duration::from_secs(5);
                    let result = (|| -> anyhow::Result<()> {
                        // A dedicated connection permits reconnect without retaining
                        // a closed shared bus singleton or another module's names.
                        let address = gio::dbus_address_get_for_bus_sync(gio::BusType::Session, Some(&stop))?;
                        let bus = gio::DBusConnection::for_address_sync(&address,
                            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
                            None, Some(&stop))?;
                        bus.set_exit_on_close(false);
                        let name = bus_name();
                        let reply = bus.call_sync(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                            Some(&(name.as_str(), 4u32).to_variant()), None, gio::DBusCallFlags::NONE, 2000, Some(&stop))?;
                        anyhow::ensure!(reply.get::<(u32,)>() == Some((1,)), "Another process owns this runtime's drive presentation name; stop the conflicting instance and retry");
                        let info = gio::DBusNodeInfo::for_xml(XML)?;
                        let callback_engine = engine.clone();
                        let callback_runtime = runtime.clone();
                        let registration = bus.register_object(PATH, &info.lookup_interface(INTERFACE).unwrap())
                            .method_call(move |_, _, _, _, method, parameters, invocation| {
                                let engine = callback_engine.clone();
                                match method {
                                    "ListMounts" => {
                                        let task = callback_runtime.spawn(async move {
                                            let result = engine.mounted_drives().await;
                                            if let Err(error) = &result {
                                                let _ = engine.drive_presentation_error(Some(format!("GTK device publication refused: {error:#}. Mounted storage was not removed."))).await;
                                            } else if module_available() && std::env::var("GIO_USE_VOLUME_MONITOR").ok().is_none_or(|name| name == "syncjetty") {
                                                let _ = engine.drive_presentation_error(None).await;
                                            }
                                            result
                                        });
                                        glib::MainContext::ref_thread_default().spawn_local(async move {
                                            match task.await {
                                                Ok(Ok(drives)) => {
                                                    let rows = drives.into_iter().map(|drive| (drive.account_id, drive.email, drive.mount_id, drive.root_uri, drive.icon)).collect::<Vec<_>>();
                                                    invocation.return_value(Some(&(rows,).to_variant()));
                                                }
                                                result => invocation.return_dbus_error("io.github.syncjetty.Drives.Error", &format!("Cannot list mounted drives: {result:?}")),
                                            }
                                        });
                                    }
                                    "Unmount" => {
                                        let Some((id, session)) = parameters.get::<(String, u64)>() else {
                                            invocation.return_dbus_error("org.freedesktop.DBus.Error.InvalidArgs", "Expected stable account ID and mount session");
                                            return;
                                        };
                                        let task = callback_runtime.spawn(async move { engine.unmount_drive(&id, session).await });
                                        glib::MainContext::ref_thread_default().spawn_local(async move {
                                            match task.await {
                                                Ok(Ok(())) => invocation.return_value(Some(&().to_variant())),
                                                Ok(Err(error)) => invocation.return_dbus_error("io.github.syncjetty.Drives.Busy", &format!("{error:#}")),
                                                Err(error) => invocation.return_dbus_error("io.github.syncjetty.Drives.Error", &format!("Safe unmount request failed: {error}")),
                                            }
                                        });
                                    }
                                    _ => invocation.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", "Unknown drive control"),
                                }
                            }).build()?;
                        let mut last_module = None;
                        while !stop.is_cancelled() && !bus.is_closed() {
                            while context.pending() { context.iteration(false); }
                            let override_monitor = std::env::var("GIO_USE_VOLUME_MONITOR").ok().filter(|name| name != "syncjetty");
                            let installed = module_available() && override_monitor.is_none();
                            if last_module != Some(installed) {
                                let error = if let Some(name) = override_monitor {
                                    Some(format!("GIO_USE_VOLUME_MONITOR={name} bypasses safe Syncjetty device actions. Remove that override or select syncjetty and restart the file managers and daemon. Mounted storage is retained."))
                                } else {
                                    (!installed).then(|| "GTK device integration is not installed. Install the Syncjetty GIO module and GVfs, then restart Strata/GNOME Files. The streamed drives remain usable at their approved locations.".into())
                                };
                                let _ = runtime.block_on(engine.drive_presentation_error(error));
                                last_module = Some(installed);
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        let _ = bus.unregister_object(registration);
                        let _ = bus.close_sync(None::<&gio::Cancellable>);
                        anyhow::ensure!(stop.is_cancelled(), "Desktop session bus disconnected; retrying publication without changing mounted storage");
                        Ok(())
                    })();
                    if let Err(error) = result {
                        if !stop.is_cancelled() {
                            let _ = runtime.block_on(engine.drive_presentation_error(Some(format!("GTK device publication unavailable: {error:#}. Check the session D-Bus service; publication retries automatically. Mounted storage is retained."))));
                        }
                    }
                }
            }).is_err() {
                let _ = runtime.block_on(engine.drive_presentation_error(Some("GTK device publication context unavailable. Restart Syncjetty after checking desktop integration; mounted storage is retained.".into())));
            }
        });
        Self { cancel, worker: Some(worker) }
    }

    pub(crate) async fn stop(mut self) {
        self.cancel.cancel();
        if let Some(worker) = self.worker.take() { let _ = tokio::task::spawn_blocking(move || worker.join()).await; }
    }
}
