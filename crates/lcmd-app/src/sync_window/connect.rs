//! Connecting the servers of typed folders before they are compared, as a panel
//! does for a typed address.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use lcmd_core::Location;

use super::View;
use crate::i18n::{Fill, gettext};
use crate::network::MountFailure;
use crate::window::LcmdWindow;

/// Whether `location` is on a server that may need connecting first.
pub(super) fn is_server(location: &Location) -> bool {
    matches!(location, Location::Remote { uri } if crate::network::is_server_uri(uri))
}

/// Connects the servers of `typed` that are not, over `host`, then presses
/// `compare` again with the folders to read in `connected`.
pub(super) fn connect(
    window: &LcmdWindow,
    host: &glib::WeakRef<gtk::Widget>,
    compare: &gtk::Button,
    view: &Rc<View>,
    connected: &Rc<RefCell<Option<[[Location; 2]; 2]>>>,
    typed: [Location; 2],
) {
    compare.set_sensitive(false);
    let revision = view.state.borrow().revision;
    let window = window.downgrade();
    let host = host.clone();
    let compare = compare.downgrade();
    let view = Rc::downgrade(view);
    let connected = Rc::clone(connected);
    glib::spawn_future_local(async move {
        let mut read = typed.clone();
        let mut failure = None;
        for location in &mut read {
            let Location::Remote { uri } = location else {
                continue;
            };
            if !crate::network::needs_mount(uri).await {
                continue;
            }
            let (Some(window), Some(host), Some(view)) =
                (window.upgrade(), host.upgrade(), view.upgrade())
            else {
                return;
            };
            view.status(&gettext("Connecting…"), false);
            let (sender, receiver) = async_channel::bounded(1);
            if crate::network::mount_server_of(&window, &host, uri, move |result| {
                let _ = sender.try_send(result);
            })
            .is_none()
            {
                continue;
            }
            match receiver.recv().await {
                Ok(Ok(mounted)) => *uri = mounted,
                Ok(Err(error)) => {
                    failure = Some(error);
                    break;
                }
                // Dropped without an answer.
                Err(_) => {
                    failure = Some(MountFailure::Cancelled);
                    break;
                }
            }
        }
        let (Some(compare), Some(view)) = (compare.upgrade(), view.upgrade()) else {
            return;
        };
        compare.set_sensitive(true);
        match failure {
            Some(MountFailure::Failed(message)) => view.status(
                // Translators: {error} is the reason.
                &gettext("Comparison failed: {error}").fill(&[("error", &message)]),
                true,
            ),
            Some(failure) => view.status(&failure.message(), true),
            None if view.state.borrow().revision != revision => {
                view.status(&gettext("Options changed. Compare again."), false);
            }
            None => {
                connected.replace(Some([typed, read]));
                compare.emit_clicked();
            }
        }
    });
}
