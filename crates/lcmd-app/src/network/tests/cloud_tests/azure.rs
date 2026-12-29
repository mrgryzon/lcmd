//! Opt-in GUI tests of the Azure support against a real storage
//! account. Skipped (they return at once) unless `LCMD_TEST_AZURE_ACCOUNT`
//! and `LCMD_TEST_AZURE_KEY` are set and `LCMD_TEST_AZURE_CONTAINER` is not
//! (that one means Azurite); `tools/test-in-container.sh` passes them from
//! `LCMD_TEST_ENV_FILE` only when asked to. The tests create containers and
//! shares named `lcmd-test-…` and delete them again; they touch nothing
//! else. The key is typed into the Connect dialog like a user does and never
//! printed; screenshots show the account name, so the test script's
//! `LCMD_SHOT_DIR` must not be published. The Data Lake test runs only with
//! `LCMD_TEST_AZURE_HNS=enabled`.

use super::aws::{Cleanup, button, child_uri, random_suffix, remote, sha256, wait_long};
use super::*;
use crate::tests::patience::PATIENCE_SECS;

struct Azure {
    account: String,
    key: String,
    endpoint: Option<String>,
    hns: bool,
}

impl Azure {
    fn from_env() -> Option<Self> {
        let get = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        if get("LCMD_TEST_AZURE_CONTAINER").is_some() {
            return None;
        }
        Some(Self {
            account: get("LCMD_TEST_AZURE_ACCOUNT")?,
            key: get("LCMD_TEST_AZURE_KEY")?,
            endpoint: get("LCMD_TEST_AZURE_ENDPOINT"),
            hns: get("LCMD_TEST_AZURE_HNS").as_deref() == Some("enabled"),
        })
    }
}

fn select_type(root: &gtk::Widget, label: &str) {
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
                .is_some_and(|item| item.string() == label)
        })
        .unwrap_or_else(|| panic!("{label} offered"));
    types.set_selected(index);
    Harness::pump(Duration::from_millis(150));
}

/// What the Connect dialog is given.
struct Login<'a> {
    provider: CloudProvider,
    account: &'a str,
    container: &'a str,
    endpoint: &'a str,
    key: &'a str,
}

fn type_label(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::AzureDfs => "Azure Data Lake Storage (dfs)",
        CloudProvider::AzureFiles => "Azure Files (file shares)",
        _ => "Azure Blob Storage",
    }
}

fn container_title(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::AzureDfs => "File system (optional)",
        CloudProvider::AzureFiles => "Share (optional)",
        _ => "Container (optional)",
    }
}

fn connect(harness: &Harness, login: &Login) {
    let (_dialog, root) = fill_connect_in(harness, login);
    button(&root, "Connect").emit_clicked();
    wait_long(harness, "the connection", PATIENCE_SECS, &|| {
        harness.window.visible_dialog().is_none()
    });
}

/// Opens Connect to server on the right side and fills it.
fn fill_connect_in(harness: &Harness, login: &Login) -> (adw::Dialog, gtk::Widget) {
    crate::network::present(&harness.window, Side::Right, None);
    let dialog = harness.window.visible_dialog().expect("Connect dialog");
    let root: gtk::Widget = dialog.clone().upcast();
    select_type(&root, type_label(login.provider));
    entry_row(&root, "Storage account").set_text(login.account);
    entry_row(&root, container_title(login.provider)).set_text(login.container);
    entry_row(&root, "Endpoint (optional)").set_text(login.endpoint);
    widgets_of::<adw::PasswordEntryRow>(&root)
        .into_iter()
        .find(|row| row.title() == "Account key or SAS token")
        .expect("the key row")
        .set_text(login.key);
    Harness::pump(Duration::from_millis(300));
    (dialog, root)
}

impl Harness {
    /// F7 with `name` typed into the form.
    fn make_folder(&self, name: &str) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Right));
        self.activate("mkdir");
        self.wait("new folder form", &|| self.form_open());
        let form: gtk::Widget = self.window.operations().test_form().unwrap().upcast();
        widgets_of::<gtk::Entry>(&form)
            .into_iter()
            .next()
            .unwrap()
            .set_text(name);
        button(&form, "Create").emit_clicked();
        wait_long(self, "the new folder", PATIENCE_SECS, &|| {
            self.names(Side::Right).contains(&name.to_owned())
        });
    }

    /// F8 on `name` in the right panel; waits until it is gone.
    fn delete_entry(&self, name: &str) {
        self.select(Side::Right, name);
        self.activate("delete");
        self.confirm_delete();
        wait_long(self, "the deletion", 120, &|| {
            self.window.dispatch(Msg::Refresh);
            Harness::pump(Duration::from_millis(500));
            self.loaded(Side::Right) && !self.names(Side::Right).contains(&name.to_owned())
        });
    }

    fn refresh_right(&self) {
        self.window.dispatch(Msg::SwitchActiveTo(Side::Right));
        self.window.dispatch(Msg::Refresh);
        Harness::pump(Duration::from_millis(500));
        wait_long(self, "the listing", PATIENCE_SECS, &|| {
            self.loaded(Side::Right)
        });
    }
}

fn make_big_file(path: &Path, bytes: u64) {
    let status = std::process::Command::new("head")
        .args(["-c", &bytes.to_string(), "/dev/urandom"])
        .stdout(std::fs::File::create(path).unwrap())
        .status()
        .expect("head");
    assert!(status.success());
}

/// The operations every Azure service must do, in the folder `run_uri` of the
/// right panel (already made): F5 and F6 in and out, F7, rename, F8, names with
/// spaces and non-ASCII characters and a big file (`big_bytes`).
#[allow(clippy::too_many_lines)]
fn operations(harness: &Harness, run_uri: &str, big_bytes: u64, label: &str) {
    let down = harness.directory.join("down");
    let up = harness.directory.join("up");
    std::fs::create_dir_all(&down).unwrap();
    std::fs::create_dir_all(&up).unwrap();
    let backend = crate::network::cloud::backend().expect("cloud backend");
    harness.go(Side::Right, remote(run_uri));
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
    harness.refresh_right();
    let mut expected: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    expected.sort();
    wait_long(harness, "uploaded names", PATIENCE_SECS, &|| {
        harness.names(Side::Right) == expected
    });
    for (index, name) in names.iter().enumerate() {
        assert_eq!(
            read_object(backend, &child_uri(run_uri, name)).as_deref(),
            Some(format!("content of {name} {index}").as_bytes()),
            "{label}: {name} in the cloud"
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
            "{label}: {name} downloaded"
        );
    }

    // F7 inside the run folder, with a space in the name: a folder that
    // survives a refresh while empty, can be entered and left, and holds
    // files.
    harness.make_folder("sub folder");
    let sub_uri = child_uri(run_uri, "sub folder");
    assert!(
        backend
            .stat(&remote(&sub_uri))
            .expect("stat the new folder")
            .is_dir(),
        "{label}: the new folder is a folder"
    );
    harness.refresh_right();
    assert!(
        harness
            .names(Side::Right)
            .contains(&"sub folder".to_owned()),
        "{label}: the empty folder survives a refresh"
    );
    harness.go(Side::Right, remote(&sub_uri));
    assert!(
        harness.names(Side::Right).is_empty(),
        "{label}: the new folder lists as empty: {:?}",
        harness.names(Side::Right)
    );
    std::fs::write(up.join("inner.txt"), b"inside the folder").unwrap();
    harness.go(Side::Left, Location::local(&up));
    harness.copy_or_move("copy", "Copy", Side::Left, "inner.txt", 120);
    harness.window.dispatch(Msg::SwitchActiveTo(Side::Right));
    harness.window.dispatch(Msg::GoParent);
    // (A container or share root may be written with or without the slash.)
    let same = |location: Location| match location {
        Location::Remote { uri } => CloudUri::parse(&uri)
            .map(|uri| uri.to_uri().trim_end_matches('/').to_owned())
            .ok(),
        _ => None,
    };
    let run_id = same(remote(run_uri));
    wait_long(harness, "the parent", PATIENCE_SECS, &|| {
        harness.loaded(Side::Right) && same(harness.window.location(Side::Right)) == run_id
    });

    // Rename a file and the folder (with its content).
    let rename = |old: &str, new: &str| {
        let entry = harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .find(|entry| entry.name == old)
            .cloned()
            .unwrap_or_else(|| panic!("{label}: no entry {old}"));
        harness
            .window
            .operations()
            .rename_entry(Side::Right, &entry, new, false);
        wait_long(harness, "the rename", PATIENCE_SECS, &|| {
            harness.window.dispatch(Msg::Refresh);
            Harness::pump(Duration::from_millis(500));
            let names = harness.names(Side::Right);
            names.contains(&new.to_owned()) && !names.contains(&old.to_owned())
        });
    };
    rename("日本語.txt", "日本 renamed.txt");
    rename("sub folder", "sub renamed");
    assert_eq!(
        read_object(
            backend,
            &child_uri(&child_uri(run_uri, "sub renamed"), "inner.txt")
        )
        .as_deref(),
        Some(b"inside the folder".as_slice()),
        "{label}: the renamed folder keeps its content"
    );

    // F6 in and out.
    std::fs::write(up.join("moveme.txt"), b"moved around").unwrap();
    harness.go(Side::Left, Location::local(&up));
    harness.copy_or_move("move", "Move", Side::Left, "moveme.txt", 120);
    assert!(!up.join("moveme.txt").exists(), "moved away from the disk");
    harness.refresh_right();
    wait_long(harness, "the moved object", PATIENCE_SECS, &|| {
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
    assert!(read_object(backend, &child_uri(run_uri, "moveme.txt")).is_none());

    // A big file: chunked upload and download, SHA-256 compared.
    let big = up.join("big.bin");
    make_big_file(&big, big_bytes);
    let before = sha256(&big);
    harness.go(Side::Left, Location::local(&up));
    let started = Instant::now();
    harness.copy_or_move("copy", "Copy", Side::Left, "big.bin", 900);
    eprintln!(
        "{label}: upload of {big_bytes} bytes took {:?}",
        started.elapsed()
    );
    harness.refresh_right();
    wait_long(harness, "the big object", PATIENCE_SECS, &|| {
        harness
            .window
            .panel(Side::Right)
            .entries()
            .iter()
            .any(|entry| entry.name == "big.bin" && entry.size == Some(big_bytes))
    });
    harness.go(Side::Left, Location::local(&down));
    let started = Instant::now();
    harness.copy_or_move("copy", "Copy", Side::Right, "big.bin", 900);
    eprintln!("{label}: download took {:?}", started.elapsed());
    assert_eq!(
        sha256(&down.join("big.bin")),
        before,
        "{label}: SHA-256 after the round trip"
    );

    // F8: the renamed folder, with its content.
    harness.go(Side::Right, remote(run_uri));
    harness.delete_entry("sub renamed");
    assert!(
        backend.stat(&remote(&sub_uri)).is_err(),
        "{label}: the folder is gone"
    );
}

fn blob_login<'a>(azure: &'a Azure, container: &'a str, endpoint: &'a str) -> Login<'a> {
    Login {
        provider: CloudProvider::Azure,
        account: &azure.account,
        container,
        endpoint,
        key: &azure.key,
    }
}

/// Azure Blob: the account level makes the container, the container is
/// connected to directly (with the endpoint as the user's file has it), then
/// the account level deletes it again.
#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and a real Azure account in the environment"]
fn real_azure_blob_account_level_and_operations() {
    let Some(azure) = Azure::from_env() else {
        return;
    };
    let container = format!("lcmd-test-{}", random_suffix());
    let account_uri = format!("azure://{}/", azure.account);
    let container_uri = format!("{account_uri}{container}/");
    let _cleanup = Cleanup {
        uri: container_uri.clone(),
    };
    let harness = Harness::new("azblob", Location::local(std::env::temp_dir()));
    // Account level, default endpoint: the containers; F7 makes one.
    connect(&harness, &blob_login(&azure, "", ""));
    wait_long(&harness, "the container list", PATIENCE_SECS, &|| {
        harness.loaded(Side::Right) && harness.window.location(Side::Right) == remote(&account_uri)
    });
    crate::places::gui_tests::places_tests::screenshot("azure-account-containers");
    harness.make_folder(&container);
    harness.refresh_right();
    assert!(harness.names(Side::Right).contains(&container));

    // The container itself, through the endpoint as the account's page gives
    // it (with the trailing slash).
    let endpoint = azure.endpoint.clone().unwrap_or_default();
    connect(&harness, &blob_login(&azure, &container, &endpoint));
    wait_long(&harness, "the container listing", PATIENCE_SECS, &|| {
        harness.loaded(Side::Right)
            && harness.window.location(Side::Right) == remote(&container_uri)
    });
    crate::places::gui_tests::places_tests::screenshot("azure-container-listing");
    operations(&harness, &container_uri, 157_286_400, "blob");

    // Back at the account level: F8 deletes the container.
    connect(&harness, &blob_login(&azure, "", ""));
    wait_long(&harness, "the container list again", PATIENCE_SECS, &|| {
        harness.loaded(Side::Right) && harness.names(Side::Right).contains(&container)
    });
    harness.delete_entry(&container);
}

/// Azure Files (and, with an HNS account, Data Lake): real directories on a
/// share or file system the test makes at the account level.
fn directories_service(provider: CloudProvider, prefix: &str, big_bytes: u64) {
    let Some(azure) = Azure::from_env() else {
        return;
    };
    if provider == CloudProvider::AzureDfs && !azure.hns {
        return;
    }
    let root = format!("lcmd-test-{}", random_suffix());
    let account_uri = format!("{}://{}/", provider.scheme(), azure.account);
    let root_uri = format!("{account_uri}{root}/");
    let _cleanup = Cleanup {
        uri: root_uri.clone(),
    };
    let harness = Harness::new(prefix, Location::local(std::env::temp_dir()));
    let login = Login {
        provider,
        account: &azure.account,
        container: "",
        endpoint: "",
        key: &azure.key,
    };
    connect(&harness, &login);
    wait_long(&harness, "the share list", PATIENCE_SECS, &|| {
        harness.loaded(Side::Right) && harness.window.location(Side::Right) == remote(&account_uri)
    });
    crate::places::gui_tests::places_tests::screenshot(&format!("{prefix}-account"));
    harness.make_folder(&root);
    harness.refresh_right();
    harness.go(Side::Right, remote(&root_uri));
    crate::places::gui_tests::places_tests::screenshot(&format!("{prefix}-share"));
    operations(&harness, &root_uri, big_bytes, prefix);

    // F8 at the account level deletes the share.
    harness.go(Side::Right, remote(&account_uri));
    harness.delete_entry(&root);
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and a real Azure account in the environment"]
fn real_azure_files_share_operations() {
    // Larger than the 4 MiB of one Put Range.
    directories_service(CloudProvider::AzureFiles, "azfiles", 12 * 1024 * 1024 + 345);
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and a real Azure account (with HNS) in the environment"]
fn real_azure_dfs_filesystem_operations() {
    directories_service(CloudProvider::AzureDfs, "azdfs", 160 * 1024 * 1024);
}

/// A wrong key, a wrong account name and a missing container: the Connect
/// dialog's details say what is wrong, and never show the key.
#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and a real Azure account in the environment"]
fn real_azure_connect_failures_show_useful_details() {
    let Some(azure) = Azure::from_env() else {
        return;
    };
    let harness = Harness::new("azfail", Location::local(std::env::temp_dir()));
    let wrong_key = "d3JvbmcgYWNjb3VudCBrZXkgZm9yIHRoZSB0ZXN0IDM3NyB3cm9uZyBrZXkgYWNjb3VudCBrZXkh";
    let missing = format!("lcmd-test-378-missing-{}", random_suffix());
    let wrong_account = format!("lcmdnoacct{}", random_suffix());
    let blob = CloudProvider::Azure;
    let mut cases: Vec<(&str, CloudProvider, &str, String, String)> = vec![
        (
            "wrong-key",
            blob,
            "",
            azure.account.clone(),
            wrong_key.to_owned(),
        ),
        ("wrong-account", blob, "", wrong_account, azure.key.clone()),
        (
            "missing-container",
            blob,
            missing.as_str(),
            azure.account.clone(),
            azure.key.clone(),
        ),
        (
            "missing-share",
            CloudProvider::AzureFiles,
            missing.as_str(),
            azure.account.clone(),
            azure.key.clone(),
        ),
    ];
    if azure.hns {
        cases.push((
            "missing-filesystem",
            CloudProvider::AzureDfs,
            missing.as_str(),
            azure.account.clone(),
            azure.key.clone(),
        ));
        cases.push((
            "wrong-key-dfs",
            CloudProvider::AzureDfs,
            "",
            azure.account.clone(),
            wrong_key.to_owned(),
        ));
    }
    let mut report = String::new();
    for (what, provider, container, account, key) in cases {
        let login = Login {
            provider,
            account: &account,
            container,
            endpoint: "",
            key: &key,
        };
        let (dialog, root) = fill_connect_in(&harness, &login);
        button(&root, "Connect").emit_clicked();
        let details = widgets_of::<gtk::Expander>(&root)
            .into_iter()
            .find(|expander| expander.label().as_deref() == Some("Details"))
            .expect("details expander");
        wait_long(&harness, "details", 90, &|| details.is_visible());
        let label = details
            .child()
            .and_downcast::<gtk::Label>()
            .expect("details text");
        assert!(label.is_selectable());
        let text = label.text().to_string();
        assert!(!text.contains(&azure.key), "{what}: the key in the details");
        assert!(!text.contains(wrong_key), "{what}: the key in the details");
        details.set_expanded(true);
        Harness::pump(Duration::from_millis(500));
        crate::places::gui_tests::places_tests::screenshot(&format!("azure-failure-{what}"));
        let summary = widgets_of::<gtk::Label>(&root)
            .iter()
            .map(|label| label.text().to_string())
            .find(|text| text.starts_with("Connection failed:"))
            .unwrap_or_default();
        {
            use std::fmt::Write as _;
            let _ = writeln!(
                report,
                "== {what}\n{summary}\n{}",
                text.replace(&azure.account, "<account>")
            );
        }
        dialog.close();
        Harness::pump(Duration::from_millis(300));
    }
    if let Some(dir) = std::env::var_os("LCMD_SHOT_DIR") {
        let _ = std::fs::write(Path::new(&dir).join("azure-failure-details.txt"), &report);
    }
    assert!(report.contains("HTTP status:"), "{report}");
    assert!(
        report.contains("check that it is spelled correctly"),
        "the wrong account name gets a hint:\n{report}"
    );
}
