//! The menu of the system on right click. It exists on Windows; a test switch
//! offers it here, and a shell script plays the helper that shows it. The
//! script keeps the request it got (`request.<number>`) and answers with the
//! lines of the file `answers`.

use super::*;
use crate::panel::interactions::system_menu::seam;
use lcmd_core::RightClick;
use lcmd_shellmenu::protocol::{Anchor, Kind, Request};

const ENTRY: &str = "System menu";

/// The harness with the menu offered, the setting `right_click` and a helper
/// that closes its menu without a choice.
fn harness(id: &str, right_click: &str) -> Harness {
    lcmd_app::command_surfaces::offer_system_menu_for_test();
    let h = Harness::with_config(id, &format!("[general]\nright_click = \"{right_click}\""));
    let dir = h.root.join("helper");
    std::fs::create_dir_all(&dir).unwrap();
    let program = dir.join("play");
    let folder = dir.display();
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\n\
             n=$(ls '{folder}' | grep -c '^pid')\n\
             echo $$ > '{folder}/pid.'$n\n\
             cat > '{folder}/part.'$n\n\
             mv '{folder}/part.'$n '{folder}/request.'$n\n\
             while read -r word rest; do\n\
             case $word in\n\
             crash) kill -9 $$ ;;\n\
             hang) exec sleep 600 ;;\n\
             wait) while [ ! -e '{folder}/go' ]; do sleep 0.05; done ;;\n\
             *) printf '\\nlcmd-shellmenu: %s\\n' \"$word${{rest:+ $rest}}\" ;;\n\
             esac\n\
             done < '{folder}/answers'\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    seam::play_helper(Some(program));
    h.answer("shown\nclosed\n");
    h
}

impl Harness {
    fn answer(&self, lines: &str) {
        std::fs::write(self.root.join("helper/answers"), lines).unwrap();
    }

    fn helper_file(&self, name: &str) -> PathBuf {
        self.root.join("helper").join(name)
    }

    /// The menus asked for so far.
    fn requests(&self) -> usize {
        (0..100)
            .take_while(|index| self.helper_file(&format!("request.{index}")).exists())
            .count()
    }

    /// Waits for the request `index` and reads it: its kind and the names or, for
    /// the empty space, the folder.
    fn request(&self, index: usize) -> (Kind, Vec<String>) {
        let request = self.whole_request(index);
        let paths = request
            .paths()
            .iter()
            .map(|path| String::from_utf16(path).unwrap())
            .map(|path| path.rsplit('\\').next().unwrap().to_owned())
            .collect();
        (request.kind(), paths)
    }

    fn whole_request(&self, index: usize) -> Request {
        let file = self.helper_file(&format!("request.{index}"));
        self.wait("the request", &|| file.exists());
        let bytes = std::fs::read(&file).unwrap();
        Request::read(&mut bytes.as_slice()).unwrap()
    }

    fn toasts(&self) -> Vec<String> {
        let mut found = Vec::new();
        walk_widgets(self.window.upcast_ref(), &mut |widget| {
            if widget.css_name() == "toast" {
                walk_widgets(widget, &mut |inner| {
                    if let Some(label) = inner.downcast_ref::<gtk::Label>() {
                        found.push(label.text().to_string());
                    }
                });
            }
        });
        found
    }

    fn wait_for_toast(&self, text: &str) {
        self.wait(text, &|| {
            self.toasts().iter().any(|toast| toast.contains(text))
        });
    }

    fn click_row(&self, name: &str, mode: &str) {
        let (row, point) = padding_of(self, name);
        click_at(self, &row, point, mode);
    }

    fn enter_zip(&self) {
        self.window.dispatch(Msg::Navigate(Location::Archive {
            container: Box::new(Location::local(self.left.join("test.zip"))),
            inner: lcmd_core::location::ArchivePath(PathBuf::new()),
        }));
        self.wait("archive listing", &|| {
            self.window
                .panel(Side::Left)
                .entries()
                .iter()
                .any(|entry| entry.name == "guide.txt")
        });
    }
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_entry_of_the_menu_opens_the_system_menu_for_the_same_items() {
    let h = harness("sysentry", "lcmd_with_system");
    // An unmarked file.
    let point = h.right_click(Side::Left, "bbb.txt");
    h.activate_item(ENTRY);
    assert_eq!(h.request(0), (Kind::Items, vec!["bbb.txt".to_owned()]));
    // It opens where the click was: inside the window, right of the row's start.
    let Anchor::Window { x, y, .. } = h.whole_request(0).anchor() else {
        panic!("a point of the window");
    };
    #[allow(clippy::cast_possible_truncation)]
    let least = point.0 as i32;
    assert!(x >= least && x < 550, "{x} in the left panel");
    assert!(y > 50 && y < 800, "{y} in the window");

    // Marked files, and a file that is not one of them.
    h.mark(&["bbb.txt", "ccc.txt"]);
    h.right_click(Side::Left, "ccc.txt");
    h.activate_item(ENTRY);
    assert_eq!(
        h.request(1),
        (
            Kind::Items,
            vec!["bbb.txt".to_owned(), "ccc.txt".to_owned()]
        )
    );
    h.right_click(Side::Left, "zzz.txt");
    h.activate_item(ENTRY);
    assert_eq!(h.request(2), (Kind::Items, vec!["zzz.txt".to_owned()]));

    // The empty space.
    h.right_click_empty(Side::Right);
    h.activate_item(ENTRY);
    assert_eq!(h.request(3), (Kind::Background, vec!["right".to_owned()]));
    assert_eq!(h.window.active(), Side::Right);
    assert_eq!(h.toasts(), Vec::<String>::new());

    // The system has no menu inside an archive.
    h.window.panel(Side::Left).focus_list();
    h.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    h.enter_zip();
    h.right_click(Side::Left, "guide.txt");
    assert!(h.item_labels_contain("Rename"));
    assert!(!h.item_labels_contain(ENTRY));
    h.close_menu();
    assert_eq!(h.requests(), 4);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_system_menu_opens_at_once_when_it_is_chosen() {
    let h = harness("sysonly", "system");
    h.click_row("ccc.txt", "right");
    assert_eq!(h.request(0), (Kind::Items, vec!["ccc.txt".to_owned()]));
    assert!(h.popover().is_none());
    assert_eq!(h.cursor(Side::Left).as_deref(), Some("ccc.txt"));
    h.right_click_empty(Side::Left);
    assert_eq!(h.request(1), (Kind::Background, vec!["left".to_owned()]));
    assert!(h.popover().is_none());

    // With Shift, lcmd's menu.
    h.click_row("bbb.txt", "shift-right");
    assert!(h.item_labels_contain("Rename"));
    h.close_menu();
    // So does the key of lcmd's menu.
    h.press(&["Shift_L+F10"]);
    assert!(h.item_labels_contain("Rename"));
    h.close_menu();
    assert_eq!(h.requests(), 2);

    // And where the system has none.
    h.enter_zip();
    h.right_click(Side::Left, "guide.txt");
    assert!(h.item_labels_contain("Rename"));
    assert!(!h.item_labels_contain(ENTRY));
    h.close_menu();
    assert_eq!(h.requests(), 2);
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn without_the_entry_the_command_still_opens_the_system_menu() {
    let h = harness("sysnone", "lcmd");
    h.right_click(Side::Left, "bbb.txt");
    assert!(h.item_labels_contain("Rename"));
    assert!(!h.item_labels_contain(ENTRY));
    h.close_menu();
    // At the cursor row, and lower for a lower row.
    let place = |index| match h.whole_request(index).anchor() {
        Anchor::Window { x, y, .. } => (x, y),
        Anchor::Pointer => panic!("a point of the window"),
    };
    for (index, name) in ["bbb.txt", "zzz.txt"].into_iter().enumerate() {
        h.window
            .panel(Side::Left)
            .select_location(&h.entry(Side::Left, name).location);
        Harness::pump(Duration::from_millis(200));
        gio::prelude::ActionGroupExt::activate_action(&h.window, "system-menu", None);
        assert_eq!(h.request(index), (Kind::Items, vec![name.to_owned()]));
    }
    assert_eq!(place(0).0, place(1).0);
    assert!(place(0).1 < place(1).1);
    // Where there is none, the command opens lcmd's menu.
    h.enter_zip();
    gio::prelude::ActionGroupExt::activate_action(&h.window, "system-menu", None);
    h.wait("lcmd's menu", &|| h.popover().is_some());
    h.close_menu();
    assert_eq!(h.requests(), 2);
}

/// The panels are read again when a command was chosen and when it is over.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_panels_are_reloaded_after_a_command() {
    let h = harness("sysreload", "system");
    let generation = || {
        let snapshot = h.window.state_snapshot();
        [Side::Left, Side::Right].map(|side| snapshot.panel(side).active_tab().listing.generation)
    };
    // Closed without a choice: nothing changed.
    let before = generation();
    h.right_click(Side::Left, "bbb.txt");
    h.request(0);
    Harness::pump(Duration::from_millis(500));
    assert_eq!(generation(), before);

    h.answer("shown\nchosen\nwait\ndone\n");
    h.right_click(Side::Left, "bbb.txt");
    let newer = |old: [u64; 2]| {
        let now = generation();
        now[0] > old[0] && now[1] > old[1]
    };
    h.wait("reloaded after the choice", &|| newer(before));
    Harness::pump(Duration::from_millis(500));
    let chosen = generation();
    std::fs::write(h.helper_file("go"), "").unwrap();
    h.wait("reloaded at the end", &|| newer(chosen));
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_helper_that_fails_is_told_and_does_no_harm() {
    let h = harness("sysfail", "system");
    for (answers, text) in [
        ("crash\n", "The system menu ended unexpectedly"),
        (
            "shown\nchosen\ncrash\n",
            "What you chose in the system menu ended unexpectedly",
        ),
        (
            "nonsense\nfailed items 80070002\n",
            "the system does not find the files",
        ),
        ("failed menu 80070005\n", "0x80070005"),
        ("shown\nfailed foreground 00000000\n", "kept the keyboard"),
    ] {
        h.answer(answers);
        h.right_click(Side::Left, "bbb.txt");
        h.wait_for_toast(text);
    }
    seam::play_helper(None);
    h.right_click(Side::Left, "bbb.txt");
    h.wait_for_toast("lcmd-shellmenu is missing");
}

/// A helper that hangs before its menu takes nothing with it, and the next
/// right click ends it.
#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn a_helper_that_hangs_makes_way_for_the_next() {
    let h = harness("syshang", "system");
    let runs = |index: u32| {
        let pid = std::fs::read_to_string(h.helper_file(&format!("pid.{index}"))).unwrap();
        // A process that ended and is not collected yet has no command line.
        std::fs::read(format!("/proc/{}/cmdline", pid.trim())).is_ok_and(|line| !line.is_empty())
    };
    h.answer("hang\n");
    h.right_click(Side::Left, "bbb.txt");
    h.request(0);
    assert!(runs(0));
    // The window goes on working.
    h.press(&["Down"]);
    assert_eq!(h.cursor(Side::Left).as_deref(), Some("ccc.txt"));

    // One that has shown its menu stays.
    h.answer("shown\nhang\n");
    h.right_click(Side::Left, "ccc.txt");
    h.request(1);
    h.wait("the first is ended", &|| !runs(0));
    Harness::pump(Duration::from_millis(500));
    h.answer("shown\nclosed\n");
    h.right_click(Side::Left, "zzz.txt");
    h.request(2);
    Harness::pump(Duration::from_millis(500));
    assert!(runs(1));
    assert_eq!(h.toasts(), Vec::<String>::new());
    let pid = std::fs::read_to_string(h.helper_file("pid.1")).unwrap();
    let _ = std::process::Command::new("kill").arg(pid.trim()).status();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn the_setting_changes_the_right_click_at_once() {
    let h = harness("syssetting", "lcmd_with_system");
    let choose = |index: u32| {
        let (close, root) = crate::settings::test_open_panels(&h.window);
        Harness::pump(Duration::from_millis(600));
        let mut row = None;
        walk_widgets(&root, &mut |widget| {
            if let Some(combo) = widget.downcast_ref::<libadwaita::ComboRow>()
                && combo.title() == "Right click opens"
            {
                row = Some(combo.clone());
            }
        });
        let row = row.expect("the setting");
        if index == 1 {
            row.grab_focus();
            Harness::pump(Duration::from_millis(300));
            screenshot("right-click-setting.png");
        }
        row.set_selected(index);
        Harness::pump(Duration::from_millis(300));
        close();
        Harness::pump(Duration::from_millis(300));
    };
    let setting = || h.window.config_snapshot().general.right_click;
    choose(1);
    assert_eq!(setting(), RightClick::Lcmd);
    h.right_click(Side::Left, "bbb.txt");
    assert!(!h.item_labels_contain(ENTRY));
    h.close_menu();
    choose(2);
    assert_eq!(setting(), RightClick::System);
    h.right_click(Side::Left, "bbb.txt");
    h.request(0);
    assert!(h.popover().is_none());
    choose(0);
    assert_eq!(setting(), RightClick::LcmdWithSystem);
    h.right_click(Side::Left, "bbb.txt");
    assert!(h.item_labels_contain(ENTRY));
    screenshot("system-menu-entry.png");
    h.close_menu();
}

#[test]
#[ignore = "requires a graphical display; run in its own process"]
fn elsewhere_there_is_neither_entry_nor_command_nor_setting() {
    let h = Harness::with_config("sysoff", "[general]\nright_click = \"system\"");
    assert!(h.window.lookup_action("system-menu").is_none());
    h.right_click(Side::Left, "bbb.txt");
    assert!(h.item_labels_contain("Rename"));
    assert!(!h.item_labels_contain(ENTRY));
    h.close_menu();
    let (close, root) = crate::settings::test_open_panels(&h.window);
    Harness::pump(Duration::from_millis(600));
    walk_widgets(&root, &mut |widget| {
        if let Some(row) = widget.downcast_ref::<libadwaita::ComboRow>() {
            assert_ne!(row.title(), "Right click opens");
        }
    });
    close();
}
