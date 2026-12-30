//! GUI test of mailboxes in one file. Enter, Ctrl+PgDn and Right open a mailbox like a
//! folder of messages, on this computer, on a `file://` location and in a ZIP archive.
//! Enter on a message in it gives a copy to the default application, Ctrl+PgDn opens the
//! message like a folder and F5 copies an attachment out of it. A text that only starts
//! like a mailbox goes to its application, and the mailbox stays as it was.
//! Ignored: run in its own process on an isolated X11 display.

use lcmd_core::location::ArchivePath;
use lcmd_core::{Location, Msg, Side};

use super::message_tests::{Harness, served, viewer_text};

/// A mailbox of a mail server has no ending.
const MAILBOX: &[u8] = b"From ann@example.org Tue Nov 14 22:13:20 2023\n\
From: Ann Smith <ann@example.org>\n\
Date: Tue, 14 Nov 2023 23:13:20 +0100\n\
Subject: Picture\n\
Content-Type: multipart/mixed; boundary=b\n\
\n\
--b\n\
Content-Type: text/plain; charset=iso-8859-2\n\
\n\
Za\xbf\xf3\xb3\xe6\n\
>From here on it is quoted.\n\
--b\n\
Content-Type: image/png; name=picture.png\n\
Content-Transfer-Encoding: base64\n\
\n\
iVBORw0KGgo=\n\
--b--\n\
\n\
From bob@example.org Wed Nov 15 08:00:00 2023\n\
From: bob@example.org\n\
Date: Wed, 15 Nov 2023 08:00:00 +0000\n\
Subject: Second\n\
\n\
Only text.\n";
const FIRST: &str = "2023-11-14 22.13.20 Ann Smith - Picture.eml";
const SECOND: &str = "2023-11-15 08.00.00 bob@example.org - Second.eml";
const TEXT: &[u8] = b"From here to there\n\nis a long way.\n";

fn harness(id: &str) -> Harness {
    let harness = Harness::new(
        id,
        &[("Sent", MAILBOX), ("old.mbox", MAILBOX), ("notes", TEXT)],
    );
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness
}

fn root(harness: &Harness, name: &str) -> Location {
    Location::Archive {
        container: Box::new(harness.entry(name).location.clone()),
        inner: ArchivePath("".into()),
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_mailbox_opens_like_a_folder_of_messages() {
    let harness = harness("mailbox");
    harness.enter_launches("notes");
    harness.enter("Sent");
    harness.wait("the mailbox", &|| harness.loaded(&harness.at("")));
    assert_eq!(harness.names(), [FIRST, SECOND]);
    harness.wait("policy info", &|| {
        harness.window.panel_fs_info(Side::Left).is_some()
    });
    for action in ["mkdir", "rename", "move", "delete"] {
        assert!(!harness.enabled(action), "{action} inside a mailbox");
    }
    assert!(harness.enabled("copy"));
    harness.enter_opens_a_copy(FIRST);

    harness.browse(FIRST);
    let message = Location::Archive {
        container: Box::new(harness.at(FIRST)),
        inner: ArchivePath("".into()),
    };
    harness.wait("the message", &|| harness.loaded(&message));
    assert_eq!(
        harness.names(),
        ["headers.txt", "message.txt", "picture.png"]
    );
    harness.copy_out("picture.png", b"\x89PNG\r\n\x1a\n");
    harness.key("message.txt", "F3");
    harness.wait("the text", &|| viewer_text(&harness).contains("Zażółć"));
    assert_eq!(std::fs::read(&harness.message).unwrap(), MAILBOX);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn mailboxes_open_with_every_key_wherever_they_are() {
    let harness = harness("mailboxkeys");
    let zip = harness.message.parent().unwrap().join("box.zip");
    crate::tests::test_input::write_zip(
        &zip,
        &[
            ("cur/Sent", MAILBOX.to_vec()),
            ("cur/old.mbox", MAILBOX.to_vec()),
            ("cur/notes", TEXT.to_vec()),
        ],
    );
    let inside = Location::Archive {
        container: Box::new(Location::local(&zip)),
        inner: ArchivePath("cur".into()),
    };
    for location in [harness.location(), served(&harness), inside] {
        harness.go(&location, "Sent");
        for name in ["Sent", "old.mbox"] {
            let root = root(&harness, name);
            for key in ["Return", "Control_L+Page_Down", "Right"] {
                harness.key(name, key);
                harness.wait(&format!("{key} on {name} in {location}"), &|| {
                    harness.loaded(&root)
                });
                assert_eq!(harness.names(), [FIRST, SECOND]);
                harness.go(&location, name);
            }
        }
        if matches!(location, Location::Archive { .. }) {
            harness.enter_opens_a_copy("notes");
        } else {
            harness.enter_launches("notes");
        }
    }
}
