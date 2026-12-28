//! The shared VFS conformance suite against local emulators: `MinIO` (S3,
//! path-style, plain HTTP) and Azurite (Azure Blob Storage). Built only with
//! the `emulator-tests` feature;
//! `tools/cloud-emulators.sh` starts both in containers bound to the loopback
//! interface, sets the variables below and runs this test (it skips without
//! docker or podman). Each test works in its own fresh folder of the bucket or
//! container the script created, or in its own new bucket or container (the
//! account level).
//!
//! The S3 tests can also run against a real AWS account, opt-in: with
//! `LCMD_TEST_S3_REGION` set (and `LCMD_TEST_S3_ENDPOINT` =
//! `https://s3.<region>.amazonaws.com`), the S3 backend uses that region and
//! virtual-hosted addressing (`LCMD_TEST_S3_PATH_STYLE=1` asks for path style).
//! Without it the emulator settings apply (path style, `us-east-1`). Bucket
//! names the tests create start with `lcmd-test-` (an IAM policy may allow only
//! those), and every folder a test made is deleted again. See
//! `tools/test-in-container.sh --cloud` (`LCMD_TEST_ENV_FILE`).
//!
//! The Azure tests can run against a real storage account the same way: with
//! `LCMD_TEST_AZURE_CONTAINER` unset, `LCMD_TEST_AZURE_ACCOUNT`, `_KEY` and
//! `_ENDPOINT` (`https://<account>.blob.core.windows.net/`) name the account.
//! Every test then makes its own container (Blob) or share (Files) named
//! `lcmd-test-…` and deletes it again. The Azure Files tests run only
//! against a real account (Azurite has no Files service); the Data Lake
//! tests only when `LCMD_TEST_AZURE_HNS=enabled` (an account with a
//! hierarchical namespace). Both skip silently otherwise.

#[path = "../../lcmd-core/tests/support/vfs_conformance.rs"]
mod support;

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};

use lcmd_cloud::{CloudConfig, CloudVfs, Timeouts};
use lcmd_core::network::{CloudProvider, CloudUri, CredentialMode, NetworkLocation, Secret};
use lcmd_core::vfs::WriteOpts;
use lcmd_core::{CancelToken, Location, Vfs};

static NEXT_FOLDER: AtomicU64 = AtomicU64::new(0);

fn env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} is not set: run tools/cloud-emulators.sh"))
}

/// How the S3 backend is addressed: (region, path style).
fn s3_addressing() -> (Option<String>, bool) {
    match std::env::var("LCMD_TEST_S3_REGION")
        .ok()
        .filter(|r| !r.is_empty())
    {
        Some(region) => (
            Some(region),
            std::env::var("LCMD_TEST_S3_PATH_STYLE").is_ok_and(|v| v == "1"),
        ),
        None => (Some("us-east-1".to_owned()), true),
    }
}

/// A fresh folder in the emulator's bucket or container; deleted (with
/// everything in it) when the test ends.
struct Folder {
    uri: CloudUri,
    cleanup: CloudVfs,
    /// The container or share made for the test (a real account): deleted
    /// with the folder.
    owned_root: Option<CloudUri>,
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = self.cleanup.remove(
            &Location::Remote {
                uri: self.uri.to_uri(),
            },
            true,
        );
        if let Some(root) = &self.owned_root {
            let _ = self
                .cleanup
                .remove(&Location::Remote { uri: root.to_uri() }, true);
        }
    }
}

impl support::Root for Folder {
    fn location(&self, name: &str) -> Location {
        let mut uri = self.uri.clone();
        for part in name.split('/') {
            uri = uri.child(part).expect("a plain name");
        }
        Location::Remote { uri: uri.to_uri() }
    }

    fn root_location(&self) -> Location {
        Location::Remote {
            uri: self.uri.to_uri(),
        }
    }
}

/// Configures a backend for `root_uri` (`s3://…` or `azure://…`) the way the
/// app does for a saved location with keys, and creates a fresh folder in it.
fn folder(
    root_uri: &str,
    endpoint: String,
    key_id: Option<String>,
    secret: String,
    addressing: (Option<String>, bool),
) -> (Box<dyn Vfs>, Box<dyn support::Root>) {
    folder_in(root_uri, Some(endpoint), key_id, secret, addressing, false)
}

/// [`folder`]; with `own_root` the bucket, container or share itself is made
/// first and deleted with the folder (it must not exist yet).
fn folder_in(
    root_uri: &str,
    endpoint: Option<String>,
    key_id: Option<String>,
    secret: String,
    addressing: (Option<String>, bool),
    own_root: bool,
) -> (Box<dyn Vfs>, Box<dyn support::Root>) {
    let (region, path_style) = addressing;
    let id = NEXT_FOLDER.fetch_add(1, Ordering::Relaxed);
    let bucket = CloudUri::parse(root_uri).expect("a bucket URI");
    let location = NetworkLocation {
        name: "emulator".to_owned(),
        uri: bucket.to_uri(),
        username: key_id,
        credential: CredentialMode::Stored,
        endpoint,
        region,
        path_style,
        ..NetworkLocation::default()
    };
    let config =
        CloudConfig::from_location(&location, Some(Secret::new(secret)), Timeouts::default());
    let vfs = CloudVfs::new().expect("a runtime");
    vfs.configure(&bucket, &config)
        .expect("configure the emulator");
    let cleanup = CloudVfs::new().expect("a runtime");
    cleanup
        .configure(&bucket, &config)
        .expect("configure the cleanup client");
    let root = bucket
        .child(&format!("conformance-{}-{id}", std::process::id()))
        .expect("a folder name");
    vfs.create_dir(&Location::Remote { uri: root.to_uri() })
        .expect("create the test folder");
    (
        Box::new(vfs),
        Box::new(Folder {
            uri: root,
            cleanup,
            owned_root: own_root.then_some(bucket),
        }),
    )
}

fn minio() -> (Box<dyn Vfs>, Box<dyn support::Root>) {
    folder(
        &format!("s3://{}/", env("LCMD_TEST_S3_BUCKET")),
        env("LCMD_TEST_S3_ENDPOINT"),
        Some(env("LCMD_TEST_S3_KEY_ID")),
        env("LCMD_TEST_S3_SECRET"),
        s3_addressing(),
    )
}

/// A real Azure storage account is addressed (no Azurite container given).
fn azure_real() -> bool {
    std::env::var("LCMD_TEST_AZURE_CONTAINER").map_or(true, |name| name.is_empty())
}

/// A name for a container or share this run makes in a real account.
fn real_name() -> String {
    let id = NEXT_FOLDER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_nanos());
    format!(
        "lcmd-test-{:08x}-{id}",
        (nanos ^ u128::from(std::process::id()) << 20) & 0xffff_ffff
    )
}

fn azure_scheme(provider: CloudProvider) -> &'static str {
    provider.scheme()
}

/// The endpoint of the Azure service `provider` in the real account: the
/// Blob endpoint as given; the default (derived from the account) for the
/// others.
fn azure_endpoint(provider: CloudProvider) -> Option<String> {
    (provider == CloudProvider::Azure).then(|| env("LCMD_TEST_AZURE_ENDPOINT"))
}

/// Whether the Data Lake tests run: the account has a hierarchical namespace.
fn azure_hns() -> bool {
    std::env::var("LCMD_TEST_AZURE_HNS").is_ok_and(|value| value == "enabled")
}

/// Azurite's container, or (a real account) a container made for the test.
fn azurite() -> (Box<dyn Vfs>, Box<dyn support::Root>) {
    if azure_real() {
        return azure_service(CloudProvider::Azure).expect("Blob is always tested");
    }
    folder(
        &format!(
            "azure://{}/{}/",
            env("LCMD_TEST_AZURE_ACCOUNT"),
            env("LCMD_TEST_AZURE_CONTAINER")
        ),
        env("LCMD_TEST_AZURE_ENDPOINT"),
        None,
        env("LCMD_TEST_AZURE_KEY"),
        (None, false),
    )
}

/// A fresh container (Blob, Data Lake) or share (Files) of the real account,
/// with a folder in it; `None` when that service is not tested here.
fn azure_service(provider: CloudProvider) -> Option<(Box<dyn Vfs>, Box<dyn support::Root>)> {
    if !azure_real() || (provider == CloudProvider::AzureDfs && !azure_hns()) {
        return None;
    }
    let account = env("LCMD_TEST_AZURE_ACCOUNT");
    let name = real_name();
    // The container or share is made through the account level first.
    let (vfs, root) = account_in(provider);
    vfs.create_dir(&remote(&root.child(&name).expect("a container name")))
        .expect("create the container or share");
    Some(folder_in(
        &format!("{}://{account}/{name}/", azure_scheme(provider)),
        azure_endpoint(provider),
        None,
        env("LCMD_TEST_AZURE_KEY"),
        (None, false),
        true,
    ))
}

mod s3_minio {
    use super::*;
    support::vfs_conformance_tests!(make: minio);
}

mod azure_azurite {
    use super::*;
    support::vfs_conformance_tests!(make: azurite);
}

/// The conformance tests of a service that only a real account has: they
/// return at once when `make` gives `None`.
macro_rules! real_only_conformance_tests {
    ($make:expr) => {
        #[test]
        fn capabilities_and_directory_operations() {
            if let Some((vfs, root)) = ($make)() {
                support::capabilities_and_directory_operations(&*vfs, &*root);
            }
        }

        #[test]
        fn file_io_and_listing() {
            if let Some((vfs, root)) = ($make)() {
                support::file_io_and_listing(&*vfs, &*root);
            }
        }

        #[test]
        fn rename_and_remove() {
            if let Some((vfs, root)) = ($make)() {
                support::rename_and_remove(&*vfs, &*root);
            }
        }

        #[test]
        fn info_and_properties() {
            if let Some((vfs, root)) = ($make)() {
                support::info_and_properties(&*vfs, &*root);
            }
        }

        #[test]
        fn errors_and_cancellation() {
            if let Some((vfs, root)) = ($make)() {
                support::errors_and_cancellation(&*vfs, &*root);
            }
        }
    };
}

mod azure_files_real {
    use super::*;
    real_only_conformance_tests!(|| azure_service(CloudProvider::AzureFiles));
}

mod azure_dfs_real {
    use super::*;
    real_only_conformance_tests!(|| azure_service(CloudProvider::AzureDfs));
}

/// A backend configured at the account level of an emulator.
fn account(
    root_uri: &str,
    endpoint: Option<String>,
    key_id: Option<String>,
    secret: String,
    addressing: (Option<String>, bool),
) -> (CloudVfs, CloudUri) {
    let (region, path_style) = addressing;
    let root = CloudUri::parse(root_uri).expect("an account URI");
    let location = NetworkLocation {
        name: "emulator account".to_owned(),
        uri: root.to_uri(),
        username: key_id,
        credential: CredentialMode::Stored,
        endpoint,
        region,
        path_style,
        ..NetworkLocation::default()
    };
    let config =
        CloudConfig::from_location(&location, Some(Secret::new(secret)), Timeouts::default());
    let vfs = CloudVfs::new().expect("a runtime");
    vfs.configure(&root, &config)
        .expect("configure the account");
    (vfs, root)
}

fn minio_account() -> (CloudVfs, CloudUri) {
    account(
        "s3:///",
        Some(env("LCMD_TEST_S3_ENDPOINT")),
        Some(env("LCMD_TEST_S3_KEY_ID")),
        env("LCMD_TEST_S3_SECRET"),
        s3_addressing(),
    )
}

fn azurite_account() -> (CloudVfs, CloudUri) {
    account_in(CloudProvider::Azure)
}

/// The account level of the Azure service `provider` (Azurite for Blob when
/// no real account is addressed).
fn account_in(provider: CloudProvider) -> (CloudVfs, CloudUri) {
    account(
        &format!(
            "{}://{}/",
            azure_scheme(provider),
            env("LCMD_TEST_AZURE_ACCOUNT")
        ),
        if azure_real() {
            azure_endpoint(provider)
        } else {
            Some(env("LCMD_TEST_AZURE_ENDPOINT"))
        },
        None,
        env("LCMD_TEST_AZURE_KEY"),
        (None, false),
    )
}

fn remote(uri: &CloudUri) -> Location {
    Location::Remote { uri: uri.to_uri() }
}

fn names(vfs: &dyn Vfs, location: &Location) -> Vec<(String, bool)> {
    let mut names = Vec::new();
    vfs.read_dir(location, &CancelToken::default(), &mut |batch| {
        names.extend(
            batch
                .into_iter()
                .map(|entry| (entry.name.to_string_lossy().into_owned(), entry.is_dir())),
        );
    })
    .expect("a listing");
    names.sort();
    names
}

/// Lists the account's buckets or containers, creates one, works in it,
/// deletes it with its contents; and checks folder markers in it.
fn account_level(vfs: &CloudVfs, root: &CloudUri, existing: &str) {
    let id = NEXT_FOLDER.fetch_add(1, Ordering::Relaxed);
    vfs.check(root, &CancelToken::default())
        .expect("the account lists");
    let listed = names(vfs, &remote(root));
    assert!(
        listed.contains(&(existing.to_owned(), true)),
        "{existing} in {listed:?}"
    );
    let name = if root.provider == CloudProvider::S3 || !azure_real() {
        format!("lcmd-test-acct-{}-{id}", std::process::id())
    } else {
        real_name()
    };
    let bucket = root.child(&name).expect("a bucket name");
    vfs.create_dir(&remote(&bucket)).expect("create a bucket");
    assert!(
        vfs.create_dir(&remote(&bucket))
            .unwrap_err()
            .is_already_exists()
    );
    assert!(names(vfs, &remote(root)).contains(&(name.clone(), true)));
    let invalid = root.child("Invalid_Name").expect("a loose name");
    assert!(vfs.create_dir(&remote(&invalid)).is_err());
    // Bucket roots lead up to the account level.
    assert_eq!(
        lcmd_core::parent_location(&remote(&bucket)),
        Some(remote(root))
    );

    // A new folder is a `key/` marker: a folder, listed once, not a file.
    // RustFS (the default S3 emulator) reads the `+` that `object_store`
    // sends for a space in a listing's prefix as a plus, so the signature
    // does not match there: S3 folder names here have no spaces.
    let name_of_folder = match root.provider {
        CloudProvider::S3 => "new-folder",
        CloudProvider::Azure | CloudProvider::AzureDfs | CloudProvider::AzureFiles => "new folder",
    };
    let folder = bucket.child(name_of_folder).expect("a folder name");
    vfs.create_dir(&remote(&folder)).expect("create a folder");
    assert_eq!(
        names(vfs, &remote(&bucket)),
        [(name_of_folder.to_owned(), true)]
    );
    assert!(
        vfs.stat(&remote(&folder))
            .expect("stat the folder")
            .is_dir()
    );
    assert_eq!(names(vfs, &remote(&folder)), Vec::<(String, bool)>::new());
    assert!(vfs.open_read(&remote(&folder)).is_err());
    // Not the zero-byte file `key` that object_store makes of `key/` on Azure.
    // (Only Blob stores folders as markers; Files and Data Lake have real
    // directories that no object `key` is made of.)
    assert!(
        root.provider != CloudProvider::Azure && root.provider != CloudProvider::S3
            || !raw_object_exists(&bucket, &folder.key),
        "a file {} next to the marker",
        folder.key
    );
    assert!(
        vfs.create_dir(&remote(&folder))
            .unwrap_err()
            .is_already_exists()
    );
    let inner = folder.child("inner").expect("a folder name");
    vfs.create_dir(&remote(&inner))
        .expect("create a folder inside");
    let mut writer = vfs
        .open_write(
            &remote(&inner.child("file.txt").expect("a name")),
            WriteOpts,
        )
        .expect("open a file");
    writer.write_all(b"data").expect("write");
    writer.flush().expect("upload");
    drop(writer);
    assert_eq!(names(vfs, &remote(&folder)), [("inner".to_owned(), true)]);
    // Renaming a folder moves its markers; deleting it deletes them.
    let renamed = bucket.child("renamed").expect("a folder name");
    vfs.rename(&remote(&folder), &remote(&renamed))
        .expect("rename a folder");
    assert_eq!(names(vfs, &remote(&bucket)), [("renamed".to_owned(), true)]);
    assert_eq!(
        names(vfs, &remote(&renamed.child("inner").expect("a name"))),
        [("file.txt".to_owned(), false)]
    );
    let empty = bucket.child("empty").expect("a folder name");
    vfs.create_dir(&remote(&empty)).expect("create a folder");
    vfs.remove(&remote(&empty), false)
        .expect("delete an empty folder");
    assert_eq!(names(vfs, &remote(&bucket)), [("renamed".to_owned(), true)]);

    // A bucket with contents is not deleted without `recursive`.
    assert!(vfs.remove(&remote(&bucket), false).is_err());
    vfs.remove(&remote(&bucket), true)
        .expect("delete the bucket");
    assert!(!names(vfs, &remote(root)).contains(&(name, true)));
}

/// Whether the object `key` (exactly) exists in the bucket or container of
/// `bucket`, asked through a plain `object_store` client.
fn raw_object_exists(bucket: &CloudUri, key: &str) -> bool {
    use lcmd_cloud::object_store::path::Path;
    use lcmd_cloud::object_store::{ClientOptions, ObjectStore, ObjectStoreExt};
    let options = ClientOptions::new().with_allow_http(true);
    let store: Box<dyn ObjectStore> = match bucket.provider {
        CloudProvider::S3 => Box::new(
            lcmd_cloud::object_store::aws::AmazonS3Builder::new()
                .with_endpoint(if s3_addressing().1 {
                    env("LCMD_TEST_S3_ENDPOINT")
                } else {
                    // Virtual-hosted: the bucket is a label of the host name.
                    env("LCMD_TEST_S3_ENDPOINT").replacen(
                        "://",
                        &format!("://{}.", bucket.container),
                        1,
                    )
                })
                .with_bucket_name(&bucket.container)
                .with_virtual_hosted_style_request(!s3_addressing().1)
                .with_region(s3_addressing().0.unwrap_or_default())
                .with_access_key_id(env("LCMD_TEST_S3_KEY_ID"))
                .with_secret_access_key(env("LCMD_TEST_S3_SECRET"))
                .with_client_options(options)
                .build()
                .expect("an S3 client"),
        ),
        CloudProvider::Azure | CloudProvider::AzureDfs | CloudProvider::AzureFiles => Box::new(
            lcmd_cloud::object_store::azure::MicrosoftAzureBuilder::new()
                .with_endpoint(env("LCMD_TEST_AZURE_ENDPOINT"))
                .with_account(&bucket.account)
                .with_container_name(&bucket.container)
                .with_access_key(env("LCMD_TEST_AZURE_KEY"))
                .with_client_options(options)
                .build()
                .expect("an Azure client"),
        ),
    };
    let path = Path::parse(key).expect("a key");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async move { store.head(&path).await.is_ok() })
}

#[test]
fn s3_minio_account_level_and_markers() {
    let (vfs, root) = minio_account();
    account_level(&vfs, &root, &env("LCMD_TEST_S3_BUCKET"));
}

#[test]
fn azure_azurite_account_level_and_markers() {
    let (vfs, root) = azurite_account();
    if azure_real() {
        // A real account: its own existing container to look for.
        let existing = root.child(&real_name()).expect("a container name");
        vfs.create_dir(&remote(&existing)).expect("a container");
        account_level(&vfs, &root, existing.container.as_str());
        let _ = vfs.remove(&remote(&existing), true);
    } else {
        account_level(&vfs, &root, &env("LCMD_TEST_AZURE_CONTAINER"));
    }
}

/// The account level of Azure Files (shares) and of Data Lake (file
/// systems), real account only.
fn real_account_level(provider: CloudProvider) {
    if !azure_real() || (provider == CloudProvider::AzureDfs && !azure_hns()) {
        return;
    }
    let (vfs, root) = account_in(provider);
    let existing = root.child(&real_name()).expect("a name");
    vfs.create_dir(&remote(&existing)).expect("make the first");
    account_level(&vfs, &root, existing.container.as_str());
    let _ = vfs.remove(&remote(&existing), true);
}

#[test]
fn azure_files_real_account_level() {
    real_account_level(CloudProvider::AzureFiles);
}

#[test]
fn azure_dfs_real_account_level() {
    real_account_level(CloudProvider::AzureDfs);
}
