//! Opt-in GUI test of the S3 support against a real AWS account.
//! Skipped (it returns at once) unless `LCMD_TEST_S3_REGION`, `_BUCKET`,
//! `_KEY_ID` and `_SECRET` are set; `tools/test-in-container.sh` passes them
//! from `LCMD_TEST_ENV_FILE` only when asked to. The test touches the given
//! bucket (in a folder of its own, deleted at the end) and creates and
//! deletes one bucket named `lcmd-test-364-…`. The keys are typed into the
//! Connect dialog like a user does and never printed.

use super::*;
use crate::tests::patience::PATIENCE_SECS;

struct Aws {
    region: String,
    bucket: String,
    key_id: String,
    secret: String,
}

impl Aws {
    fn from_env() -> Option<Self> {
        let get = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Some(Self {
            region: get("LCMD_TEST_S3_REGION")?,
            bucket: get("LCMD_TEST_S3_BUCKET")?,
            key_id: get("LCMD_TEST_S3_KEY_ID")?,
            secret: get("LCMD_TEST_S3_SECRET")?,
        })
    }
}

/// A short random suffix for names that must not collide between runs.
pub(super) fn random_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    format!(
        "{:08x}",
        (nanos ^ u128::from(std::process::id()) << 20) & 0xffff_ffff
    )
}

pub(super) fn wait_long(harness: &Harness, what: &str, seconds: u64, condition: &dyn Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    // Evaluated once per round: it may stop holding again.
    while !condition() {
        if Instant::now() < deadline {
            Harness::pump(Duration::from_millis(50));
            continue;
        }
        crate::places::gui_tests::places_tests::screenshot(&format!(
            "aws-timeout-{}",
            what.replace(' ', "-")
        ));
        eprintln!(
            "form {} idle {} question {}",
            harness.window.operations().test_has_form(),
            harness.window.operations().test_jobs_idle(),
            harness.window.operations().test_question().is_some()
        );
        panic!("timed out waiting for {what}");
    }
}

pub(super) fn sha256(path: &Path) -> String {
    let output = std::process::Command::new("sha256sum")
        .arg(path)
        .output()
        .expect("sha256sum");
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn select_type(root: &gtk::Widget) {
    let types = widgets_of::<gtk::DropDown>(root)
        .into_iter()
        .next()
        .expect("type list");
    let model = types.model().unwrap();
    let index = (0..model.n_items())
        .find(|index| {
            model
                .item(*index)
                .and_downcast::<gtk::StringObject>()
                .is_some_and(|item| item.string() == "Amazon S3 (or compatible)")
        })
        .expect("S3 offered");
    types.set_selected(index);
    Harness::pump(Duration::from_millis(150));
}

pub(super) fn button(root: &gtk::Widget, label: &str) -> gtk::Button {
    widgets_of::<gtk::Button>(root)
        .into_iter()
        .find(|button| button.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("no button {label}"))
}

/// Connect to server → Amazon S3 with `region`, no endpoint, an optional bucket;
/// the right panel shows the result.
fn connect(harness: &Harness, aws: &Aws, bucket: &str, secret: &str, region: &str) {
    crate::network::present(&harness.window, Side::Right, None);
    let dialog = harness.window.visible_dialog().expect("Connect dialog");
    let root: gtk::Widget = dialog.clone().upcast();
    select_type(&root);
    entry_row(&root, "Bucket (optional)").set_text(bucket);
    entry_row(&root, "Region (optional)").set_text(region);
    entry_row(&root, "Access key ID").set_text(&aws.key_id);
    widgets_of::<adw::PasswordEntryRow>(&root)
        .into_iter()
        .find(|row| row.title() == "Secret access key")
        .unwrap()
        .set_text(secret);
    Harness::pump(Duration::from_millis(300));
    // No screenshot of the form: it shows the access key id.
    button(&root, "Connect").emit_clicked();
    wait_long(harness, "the connection", PATIENCE_SECS, &|| {
        harness.window.visible_dialog().is_none()
    });
}

/// Deletes the run's folder when the test ends, also when it fails.
pub(super) struct Cleanup {
    pub(super) uri: String,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(backend) = crate::network::cloud::backend() {
            let _ = backend.remove(
                &Location::Remote {
                    uri: self.uri.clone(),
                },
                true,
            );
        }
    }
}

impl Harness {
    pub(super) fn copy_or_move(
        &self,
        action: &str,
        label: &str,
        side: Side,
        name: &str,
        seconds: u64,
    ) {
        wait_long(self, "the previous form to close", PATIENCE_SECS, &|| {
            !self.form_open()
        });
        self.select(side, name);
        self.activate(action);
        self.wait("operation form", &|| {
            self.window.operations().test_has_form()
        });
        Harness::pump(Duration::from_millis(300));
        let form: gtk::Widget = self.window.operations().test_form().unwrap().upcast();
        button(&form, label).emit_clicked();
        wait_long(self, "operations idle", seconds, &|| {
            self.window.operations().test_jobs_idle() && !self.form_open()
        });
        Harness::pump(Duration::from_millis(500));
    }

    /// A form is showing (the weak reference of a closed one may linger).
    pub(super) fn form_open(&self) -> bool {
        self.window
            .operations()
            .test_form()
            .is_some_and(|form| form.is_mapped())
    }

    /// Waits until the delete confirmation has counted, then confirms it.
    pub(super) fn confirm_delete(&self) {
        wait_long(self, "the delete confirmation", PATIENCE_SECS, &|| {
            self.window
                .operations()
                .test_alert()
                .is_some_and(|alert| alert.is_mapped() && !alert.body().contains("Counting"))
        });
        let alert = self.window.operations().test_alert().unwrap();
        self.window.operations().test_confirm_delete();
        alert.force_close();
        Harness::pump(Duration::from_millis(500));
    }

    pub(super) fn go(&self, side: Side, location: Location) {
        self.window.dispatch(Msg::SwitchActiveTo(side));
        self.window.dispatch(Msg::Navigate(location));
        Harness::pump(Duration::from_millis(300));
        wait_long(self, "the folder", PATIENCE_SECS, &|| self.loaded(side));
    }
}

pub(super) fn child_uri(parent: &str, name: &str) -> String {
    CloudUri::parse(parent)
        .unwrap()
        .child(name)
        .unwrap()
        .to_uri()
}

pub(super) fn remote(uri: &str) -> Location {
    Location::Remote {
        uri: uri.to_owned(),
    }
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and real AWS credentials in the environment"]
#[allow(clippy::too_many_lines)]
fn real_s3_bucket_operations_account_level_and_failures() {
    let Some(aws) = Aws::from_env() else {
        return;
    };
    let id = random_suffix();
    let run = format!("t364-{id}");
    let bucket_uri = format!("s3://{}/", aws.bucket);
    let run_uri = format!("{bucket_uri}{run}/");
    let _cleanup = Cleanup {
        uri: run_uri.clone(),
    };
    let harness = Harness::new("awss3", Location::local(std::env::temp_dir()));
    let down = harness.directory.join("down");
    let up = harness.directory.join("up");
    std::fs::create_dir_all(&down).unwrap();
    std::fs::create_dir_all(&up).unwrap();

    // Connect with a region and no endpoint; the bucket lists.
    connect(&harness, &aws, &aws.bucket, &aws.secret, &aws.region);
    wait_long(&harness, "the bucket listing", PATIENCE_SECS, &|| {
        harness.loaded(Side::Right) && harness.window.location(Side::Right) == remote(&bucket_uri)
    });
    crate::places::gui_tests::places_tests::screenshot("aws-bucket-listing");

    // F7: a folder for this run (a `key/` marker).
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.activate("mkdir");
    harness.wait("new folder form", &|| harness.form_open());
    let form: gtk::Widget = harness.window.operations().test_form().unwrap().upcast();
    widgets_of::<gtk::Entry>(&form)
        .into_iter()
        .next()
        .unwrap()
        .set_text(&run);
    button(&form, "Create").emit_clicked();
    wait_long(&harness, "the new folder", PATIENCE_SECS, &|| {
        harness.names(Side::Right).contains(&run)
    });
    harness.go(Side::Right, remote(&run_uri));
    harness.go(Side::Left, Location::local(&up));

    // F5 in and out, with spaces and non-ASCII names; content compared.
    let names = [
        "hello world.txt",
        "zażółć gęślą jaźń.txt",
        "日本語.txt",
        "100% #1 & more+plus.txt",
    ];
    for (index, name) in names.iter().enumerate() {
        std::fs::write(up.join(name), format!("content of {name} {index}")).unwrap();
    }
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Left));
    harness.window.dispatch(Msg::Refresh);
    for name in names {
        harness.copy_or_move("copy", "Copy", Side::Left, name, 120);
    }
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Refresh);
    let mut expected: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    expected.sort();
    wait_long(&harness, "uploaded names", PATIENCE_SECS, &|| {
        harness.names(Side::Right) == expected
    });
    let backend = crate::network::cloud::backend().expect("cloud backend");
    for (index, name) in names.iter().enumerate() {
        assert_eq!(
            read_object(backend, &child_uri(&run_uri, name)).as_deref(),
            Some(format!("content of {name} {index}").as_bytes()),
            "{name} in S3"
        );
    }
    harness.go(Side::Left, Location::local(&down));
    for name in names {
        harness.copy_or_move("copy", "Copy", Side::Right, name, 120);
    }
    for (index, name) in names.iter().enumerate() {
        assert_eq!(
            std::fs::read_to_string(down.join(name)).unwrap(),
            format!("content of {name} {index}"),
            "{name} downloaded"
        );
    }

    // F7 inside the run folder, with a space in the name.
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.activate("mkdir");
    harness.wait("new folder form", &|| harness.form_open());
    let form: gtk::Widget = harness.window.operations().test_form().unwrap().upcast();
    widgets_of::<gtk::Entry>(&form)
        .into_iter()
        .next()
        .unwrap()
        .set_text("sub folder");
    button(&form, "Create").emit_clicked();
    wait_long(&harness, "the sub folder", PATIENCE_SECS, &|| {
        harness
            .names(Side::Right)
            .contains(&"sub folder".to_owned())
    });
    let marker = backend
        .stat(&remote(&child_uri(&run_uri, "sub folder")))
        .expect("stat the folder marker");
    assert!(marker.is_dir(), "the folder marker is a folder");

    // Rename (the job behind F2/inline rename).
    let entry = harness
        .window
        .panel(Side::Right)
        .entries()
        .iter()
        .find(|entry| entry.name == "日本語.txt")
        .cloned()
        .expect("the entry");
    harness
        .window
        .operations()
        .rename_entry(Side::Right, &entry, "日本 renamed.txt", false);
    wait_long(&harness, "the rename", PATIENCE_SECS, &|| {
        harness.window.dispatch(Msg::Refresh);
        Harness::pump(Duration::from_millis(500));
        let names = harness.names(Side::Right);
        names.contains(&"日本 renamed.txt".to_owned()) && !names.contains(&"日本語.txt".to_owned())
    });

    // F6 in and out.
    std::fs::write(up.join("moveme.txt"), b"moved around").unwrap();
    harness.go(Side::Left, Location::local(&up));
    harness.copy_or_move("move", "Move", Side::Left, "moveme.txt", 120);
    assert!(!up.join("moveme.txt").exists(), "moved away from the disk");
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Refresh);
    wait_long(&harness, "the moved object", PATIENCE_SECS, &|| {
        harness
            .names(Side::Right)
            .contains(&"moveme.txt".to_owned())
    });
    harness.go(Side::Left, Location::local(&down));
    harness.copy_or_move("move", "Move", Side::Right, "moveme.txt", 120);
    assert_eq!(
        std::fs::read(down.join("moveme.txt")).unwrap(),
        b"moved around"
    );
    assert!(read_object(backend, &format!("{run_uri}moveme.txt")).is_none());

    // 150 MB: a multipart upload and a ranged download, SHA-256 compared.
    let big = up.join("big.bin");
    let status = std::process::Command::new("head")
        .args(["-c", "157286400", "/dev/urandom"])
        .stdout(std::fs::File::create(&big).unwrap())
        .status()
        .expect("head");
    assert!(status.success());
    let before = sha256(&big);
    harness.go(Side::Left, Location::local(&up));
    let started = Instant::now();
    harness.copy_or_move("copy", "Copy", Side::Left, "big.bin", 900);
    eprintln!("upload of 150 MB took {:?}", started.elapsed());
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::Refresh);
    wait_long(&harness, "the big object", PATIENCE_SECS, &|| {
        harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .any(|entry| entry.name == "big.bin" && entry.size == Some(157_286_400))
    });
    harness.go(Side::Left, Location::local(&down));
    let started = Instant::now();
    harness.copy_or_move("copy", "Copy", Side::Right, "big.bin", 900);
    eprintln!("download of 150 MB took {:?}", started.elapsed());
    assert_eq!(
        sha256(&down.join("big.bin")),
        before,
        "SHA-256 after the round trip"
    );

    // F8: the whole run folder, from the bucket root.
    harness.go(Side::Right, remote(&bucket_uri));
    harness.select(Side::Right, &run);
    harness.activate("delete");
    harness.confirm_delete();
    wait_long(&harness, "the folder to be deleted", 120, &|| {
        harness.window.dispatch(Msg::Refresh);
        Harness::pump(Duration::from_millis(500));
        harness.loaded(Side::Right) && !harness.names(Side::Right).contains(&run)
    });
    assert!(
        backend.stat(&remote(&run_uri)).is_err(),
        "the folder is gone"
    );

    // Account level: no bucket configured.
    connect(&harness, &aws, "", &aws.secret, &aws.region);
    wait_long(&harness, "the bucket list", PATIENCE_SECS, &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right).contains(&aws.bucket)
    });
    crate::places::gui_tests::places_tests::screenshot("aws-account-buckets");
    let new_bucket = format!("lcmd-test-364-{}", random_suffix());
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.activate("mkdir");
    harness.wait("new folder form", &|| harness.form_open());
    let form: gtk::Widget = harness.window.operations().test_form().unwrap().upcast();
    widgets_of::<gtk::Entry>(&form)
        .into_iter()
        .next()
        .unwrap()
        .set_text(&new_bucket);
    button(&form, "Create").emit_clicked();
    wait_long(&harness, "the new bucket", PATIENCE_SECS, &|| {
        harness.names(Side::Right).contains(&new_bucket)
    });
    harness.select(Side::Right, &new_bucket);
    harness.activate("delete");
    harness.confirm_delete();
    wait_long(&harness, "the bucket to be deleted", PATIENCE_SECS, &|| {
        !harness.names(Side::Right).contains(&new_bucket)
    });
    wait_long(&harness, "the bucket list again", PATIENCE_SECS, &|| {
        harness.window.dispatch(Msg::Refresh);
        Harness::pump(Duration::from_millis(500));
        harness.loaded(Side::Right) && harness.names(Side::Right).contains(&aws.bucket)
    });
}

/// "Test connection" with a wrong secret, a wrong region and a missing
/// bucket: the failure details say what is wrong.
#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and real AWS credentials in the environment"]
fn real_s3_test_connection_failures_show_useful_details() {
    let Some(aws) = Aws::from_env() else {
        return;
    };
    let harness = Harness::new("awsfail", Location::local(std::env::temp_dir()));
    let wrong_region = if aws.region == "us-west-2" {
        "ap-southeast-2"
    } else {
        "us-west-2"
    };
    let missing = format!("lcmd-test-364-missing-{}", random_suffix());
    let cases = [
        (
            "wrong-secret",
            aws.bucket.clone(),
            aws.region.clone(),
            "wrongSecret/for+Test364abcdefghijklmnopqrstuvwxyz0".to_owned(),
        ),
        (
            "wrong-region",
            aws.bucket.clone(),
            wrong_region.to_owned(),
            aws.secret.clone(),
        ),
        (
            "missing-bucket",
            missing,
            aws.region.clone(),
            aws.secret.clone(),
        ),
    ];
    let mut report = String::new();
    crate::network::net_locations::open(&harness.window);
    harness.wait("manager open", &|| {
        crate::network::net_locations::current().is_some()
    });
    let manager = crate::network::net_locations::current().unwrap();
    for (what, bucket, region, secret) in cases {
        EditForm::open(&manager, None);
        harness.wait("form open", &|| manager.form.borrow().is_some());
        let form = manager.form.borrow().clone().unwrap();
        let model = form.protocol.model().unwrap();
        let s3 = (0..model.n_items())
            .find(|index| {
                model
                    .item(*index)
                    .and_downcast::<gtk::StringObject>()
                    .is_some_and(|item| item.string() == "Amazon S3 (or compatible)")
            })
            .expect("S3 offered");
        form.protocol.set_selected(s3);
        Harness::pump(Duration::from_millis(100));
        form.name.set_text(what);
        form.cloud.container.set_text(&bucket);
        form.cloud.region.set_text(&region);
        form.cloud.set_mode(CredentialMode::Stored);
        form.cloud.key_id.set_text(&aws.key_id);
        form.cloud.secret.set_text(&secret);
        form.submit();
        harness.wait("location saved", &|| {
            harness
                .window
                .config_snapshot()
                .network
                .locations
                .iter()
                .any(|location| location.name == what && location.secret.is_some())
        });
        harness.wait("location selected", &|| manager.selected().is_some());
        manager.status_details.set(None);
        manager.test.emit_clicked();
        let details = manager.status_details.widget().clone();
        wait_long(&harness, "details", 90, &|| details.is_visible());
        let label = details
            .child()
            .and_downcast::<gtk::Label>()
            .expect("details text");
        let text = label.text().to_string();
        assert!(
            !text.contains(&aws.secret),
            "{what}: the secret in the details"
        );
        details.set_expanded(true);
        Harness::pump(Duration::from_millis(500));
        // No screenshot: S3's error body, shown in the details, carries the
        // access key id.
        {
            use std::fmt::Write as _;
            let _ = writeln!(
                report,
                "== {what}\n{}",
                text.replace(&aws.key_id, "<key id>")
            );
        }
    }
    manager.dialog.close();
    if let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") {
        let _ = std::fs::write(Path::new(&dir).join("aws-failure-details.txt"), &report);
    }
    // Wrong credentials are 403s the user can read; the region case names the
    // right region or a redirect.
    assert!(report.contains("HTTP status:"), "{report}");
}
