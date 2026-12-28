//! The shared VFS conformance suite against the cloud backend, served by
//! `object_store`'s in-memory store (one fresh bucket per test).

#[path = "../../lcmd-core/tests/support/vfs_conformance.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lcmd_cloud::CloudVfs;
use lcmd_core::Location;
use lcmd_core::network::CloudUri;
use object_store::memory::InMemory;

static NEXT_BUCKET: AtomicU64 = AtomicU64::new(0);

/// A folder in a fresh in-memory bucket.
struct BucketFolder(CloudUri);

impl support::Root for BucketFolder {
    fn location(&self, name: &str) -> Location {
        let mut uri = self.0.clone();
        for part in name.split('/') {
            uri = uri.child(part).expect("a plain name");
        }
        Location::Remote { uri: uri.to_uri() }
    }

    fn root_location(&self) -> Location {
        Location::Remote {
            uri: self.0.to_uri(),
        }
    }
}

fn bucket() -> (Box<dyn lcmd_core::Vfs>, Box<dyn support::Root>) {
    let id = NEXT_BUCKET.fetch_add(1, Ordering::Relaxed);
    let root = CloudUri::parse(&format!("s3://conformance-{id}/")).expect("a bucket URI");
    let vfs = CloudVfs::new().expect("a runtime");
    vfs.insert_store(&root, Arc::new(InMemory::new()));
    (Box::new(vfs), Box::new(BucketFolder(root)))
}

support::vfs_conformance_tests!(make: bucket);
