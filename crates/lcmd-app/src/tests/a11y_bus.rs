//! Listens on the accessibility bus, where a screen reader listens, for the
//! announcements that really reach it. For the tests named `atspi_*`, which
//! the test script runs with that bus.

use std::{cell::RefCell, rc::Rc};

use gtk::prelude::*;

/// The politeness a screen reader is told (`AtspiLive`).
pub(crate) const POLITE: i32 = 1;
pub(crate) const ASSERTIVE: i32 = 2;

pub(crate) struct Listener {
    heard: Rc<RefCell<Vec<(i32, String)>>>,
    _subscription: gio::SignalSubscription,
}

impl Listener {
    pub(crate) fn new() -> Self {
        let session = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
        let address = session
            .call_sync(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                "org.a11y.Bus",
                "GetAddress",
                None,
                None,
                gio::DBusCallFlags::NONE,
                10_000,
                gio::Cancellable::NONE,
            )
            .expect("the accessibility bus (at-spi2-core)")
            .child_value(0)
            .get::<String>()
            .unwrap();
        let bus = gio::DBusConnection::for_address_sync(
            &address,
            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
            None,
            gio::Cancellable::NONE,
        )
        .unwrap();
        // GTK says nothing to a bus on which nobody listens for it.
        bus.call_sync(
            Some("org.a11y.atspi.Registry"),
            "/org/a11y/atspi/registry",
            "org.a11y.atspi.Registry",
            "RegisterEvent",
            Some(&("object:announcement", Vec::<String>::new(), "").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            10_000,
            gio::Cancellable::NONE,
        )
        .unwrap();
        let heard: Rc<RefCell<Vec<(i32, String)>>> = Rc::default();
        let log = Rc::clone(&heard);
        let subscription = bus.subscribe_to_signal(
            None,
            Some("org.a11y.atspi.Event.Object"),
            Some("Announcement"),
            None,
            None,
            gio::DBusSignalFlags::NONE,
            move |signal| {
                // (detail, priority, 0, text, properties)
                let politeness = signal.parameters.child_value(1).get::<i32>();
                let text = signal
                    .parameters
                    .child_value(3)
                    .as_variant()
                    .and_then(|value| value.get::<String>());
                if let (Some(politeness), Some(text)) = (politeness, text) {
                    log.borrow_mut().push((politeness, text));
                }
            },
        );
        Self {
            heard,
            _subscription: subscription,
        }
    }

    /// Everything heard so far, oldest first.
    pub(crate) fn heard(&self) -> Vec<(i32, String)> {
        self.heard.borrow().clone()
    }

    pub(crate) fn has(&self, text: &str) -> bool {
        self.heard.borrow().iter().any(|(_, said)| said == text)
    }
}
