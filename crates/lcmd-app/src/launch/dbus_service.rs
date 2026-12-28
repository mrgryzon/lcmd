//! `org.freedesktop.FileManager1`: how browsers, editors and other apps ask
//! the default file manager to reveal files ("Show in folder").

use gio::prelude::*;
use libadwaita as adw;

use crate::launch::open::{self, Target};
use crate::window::LcmdWindow;

const NAME: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";
const XML: &str = r#"<node>
  <interface name="org.freedesktop.FileManager1">
    <method name="ShowFolders">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
    <method name="ShowItems">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
    <method name="ShowItemProperties">
      <arg type="as" name="URIs" direction="in"/>
      <arg type="s" name="StartupId" direction="in"/>
    </method>
  </interface>
</node>"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Call {
    Folders,
    Items,
    Properties,
}

impl Call {
    fn parse(method: &str) -> Option<Self> {
        match method {
            "ShowFolders" => Some(Self::Folders),
            "ShowItems" => Some(Self::Items),
            "ShowItemProperties" => Some(Self::Properties),
            _ => None,
        }
    }
}

/// Resolves the URIs of one call. Items sharing a folder collapse into one
/// target (the first item gets the cursor). Bad URIs are reported, not fatal.
fn targets(call: Call, uris: &[String]) -> (Vec<Target>, Vec<String>) {
    let mut out: Vec<Target> = Vec::new();
    let mut errors = Vec::new();
    for uri in uris {
        match open::parse_uri(uri, call != Call::Folders) {
            Ok(target) => {
                if !out.iter().any(|seen| seen.location == target.location) {
                    out.push(target);
                }
            }
            Err(error) => errors.push(error),
        }
    }
    (out, errors)
}

fn window(app: &adw::Application) -> Option<LcmdWindow> {
    if crate::application::main_window(app).is_none() {
        app.activate();
    }
    crate::application::main_window(app)
}

/// Serves one call and tells `reply` how it went. The URIs are looked at off the
/// main thread, as their computer may be off; a quick disk is answered before
/// this returns.
pub(crate) fn handle(
    app: &adw::Application,
    call: Call,
    uris: Vec<String>,
    reply: impl FnOnce(Result<(), String>) + 'static,
) {
    // Kept running while the paths are looked at.
    let hold = app.hold();
    let app = app.clone();
    crate::places::navigation::answer_within(
        crate::places::navigation::LOCAL_ANSWER,
        move || {
            crate::operations::destination::held();
            targets(call, &uris)
        },
        move |found| {
            let _hold = hold;
            reply(show(&app, call, found));
        },
    );
}

fn show(
    app: &adw::Application,
    call: Call,
    (targets, errors): (Vec<Target>, Vec<String>),
) -> Result<(), String> {
    if targets.is_empty() && !errors.is_empty() {
        return Err(errors.join("; "));
    }
    for error in errors {
        eprintln!("FileManager1: {error}");
    }
    let window = window(app).ok_or_else(|| "no window available".to_owned())?;
    match (call, targets.first()) {
        (Call::Properties, Some(first)) => open::show_properties(&window, first),
        _ => open::open_in_running(&window, &targets),
    }
    Ok(())
}

fn export(connection: &gio::DBusConnection, app: &adw::Application) {
    let Ok(info) = gio::DBusNodeInfo::for_xml(XML) else {
        return;
    };
    let Some(interface) = info.lookup_interface(NAME) else {
        return;
    };
    let app = app.clone();
    let registered = connection
        .register_object(PATH, &interface)
        .method_call(move |_, _, _, _, method, parameters, invocation| {
            let Some(call) = Call::parse(method) else {
                invocation.return_error(gio::IOErrorEnum::NotSupported, "Unknown method");
                return;
            };
            let Some((uris, _startup_id)) = parameters.get::<(Vec<String>, String)>() else {
                invocation.return_error(gio::IOErrorEnum::InvalidArgument, "Bad arguments");
                return;
            };
            handle(&app, call, uris, move |result| match result {
                Ok(()) => invocation.return_value(None),
                Err(message) => {
                    invocation.return_error(gio::IOErrorEnum::InvalidArgument, &message);
                }
            });
        })
        .build();
    if let Err(error) = registered {
        eprintln!("Could not export {NAME}: {error}");
    }
}

/// Exports the interface on the session bus and asks for the well-known
/// name. When another file manager already owns the name we do not queue for
/// it, so we never take over from Nautilus, Dolphin, etc.
pub fn register(app: &adw::Application) {
    let app = app.clone();
    // The owner id is deliberately kept for the life of the process.
    let _ = gio::bus_own_name(
        gio::BusType::Session,
        NAME,
        gio::BusNameOwnerFlags::DO_NOT_QUEUE,
        move |connection, _| export(&connection, &app),
        |_, _| {},
        |_, _| {},
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn methods_are_recognised() {
        assert_eq!(Call::parse("ShowItems"), Some(Call::Items));
        assert_eq!(Call::parse("ShowFolders"), Some(Call::Folders));
        assert_eq!(Call::parse("ShowItemProperties"), Some(Call::Properties));
        assert_eq!(Call::parse("Nope"), None);
    }

    #[test]
    fn items_in_one_folder_collapse_and_bad_uris_are_reported() {
        let root = std::env::temp_dir().join(format!("lcmd-dbus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for name in ["bin", "lib"] {
            std::fs::create_dir_all(root.join("usr").join(name)).unwrap();
        }
        let uri = |path: &std::path::Path| gio::File::for_path(path).uri().to_string();
        let uris = vec![
            uri(&root.join("usr/bin")),
            uri(&root.join("usr/lib")),
            uri(&root.join("definitely/missing")),
            "http://example.com/x".to_owned(),
        ];
        let (items, errors) = targets(Call::Items, &uris);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].location,
            lcmd_core::Location::local(root.join("usr"))
        );
        assert_eq!(items[0].reveal, Some(root.join("usr/bin")));
        assert_eq!(errors.len(), 2);
        let (folders, _) = targets(Call::Folders, &uris);
        assert_eq!(folders.len(), 2);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn interface_xml_is_valid() {
        let info = gio::DBusNodeInfo::for_xml(XML).unwrap();
        let interface = info.lookup_interface(NAME).unwrap();
        for method in ["ShowFolders", "ShowItems", "ShowItemProperties"] {
            assert!(interface.lookup_method(method).is_some());
        }
    }
}
