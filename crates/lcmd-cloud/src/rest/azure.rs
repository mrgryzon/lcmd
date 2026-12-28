//! Azure Blob Storage requests over the REST layer: List Containers, Create
//! Container, Delete Container and folder markers (Put Blob, Get Blob
//! Properties, Delete Blob of `key/`).

use std::sync::Arc;

use reqwest::Method;

use super::{Endpoint, MAX_PAGES, Request, RestError, Signer, Transport, marker_key, xml};

/// The service version the requests ask for.
pub(crate) const VERSION: &str = "2023-11-03";

/// One storage account (its Blob service endpoint).
#[derive(Debug)]
pub(crate) struct AzureService {
    transport: Arc<Transport>,
    signer: Signer,
    /// The account's Blob endpoint (`https://account.blob.core.windows.net`,
    /// or an emulator's `http://127.0.0.1:10000/account`).
    endpoint: Endpoint,
}

impl AzureService {
    pub(crate) fn new(transport: Arc<Transport>, signer: Signer, endpoint: Endpoint) -> Self {
        Self {
            transport,
            signer,
            endpoint,
        }
    }

    /// The default Blob endpoint of `account`.
    pub(crate) fn default_endpoint(account: &str) -> Result<Endpoint, RestError> {
        Endpoint::parse(&format!("https://{account}.blob.core.windows.net"))
    }

    fn request(&self, method: Method) -> Request {
        Request::new(method, &self.endpoint).header("x-ms-version", VERSION)
    }

    async fn send(&self, request: &Request) -> Result<super::Response, RestError> {
        self.transport.send(request, &self.signer).await
    }

    /// The names of the account's containers (following markers).
    pub(crate) async fn list_containers(&self) -> Result<Vec<String>, RestError> {
        let mut names = Vec::new();
        let mut marker: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = self.request(Method::GET).query("comp", "list");
            if let Some(marker) = &marker {
                request = request.query("marker", marker);
            }
            let response = self.send(&request).await?;
            let page = xml::texts(
                &response.body,
                &["EnumerationResults", "Containers", "Container", "Name"],
            )
            .map_err(|problem| RestError::Invalid(problem.0))?;
            names.extend(page);
            if names.len() > xml::MAX_ITEMS {
                return Err(RestError::Invalid("too many containers".to_owned()));
            }
            marker = xml::first_text(&response.body, &["EnumerationResults", "NextMarker"])
                .map_err(|problem| RestError::Invalid(problem.0))?
                .filter(|marker| !marker.is_empty());
            if marker.is_none() {
                return Ok(names);
            }
        }
        Err(RestError::Invalid(
            "too many pages of containers".to_owned(),
        ))
    }

    /// Creates `container` (private). Not retried: a retry after a lost answer
    /// would report the container as existing.
    pub(crate) async fn create_container(&self, container: &str) -> Result<(), RestError> {
        let request = self
            .request(Method::PUT)
            .segment(container)
            .query("restype", "container")
            .no_retry();
        self.send(&request).await.map(|_| ())
    }

    /// Deletes `container` with everything in it (the service removes the
    /// blobs later; the name stays taken for a while).
    pub(crate) async fn delete_container(&self, container: &str) -> Result<(), RestError> {
        let request = self
            .request(Method::DELETE)
            .segment(container)
            .query("restype", "container");
        self.send(&request).await.map(|_| ())
    }

    pub(crate) async fn put_marker(&self, container: &str, key: &str) -> Result<(), RestError> {
        let request = self
            .request(Method::PUT)
            .segment(container)
            .key(&marker_key(key))
            .header("x-ms-blob-type", "BlockBlob");
        match self.send(&request).await {
            Ok(_) => Ok(()),
            // An account with a hierarchical namespace refuses a blob named
            // `key/` (400 InvalidUri). A directory there is the blob `key`
            // with the metadata `hdi_isfolder: true`, which is also what the
            // portal and Hadoop write; it is listed and found as `key/`.
            Err(error) if is_hns_refusal(&error) => {
                let request = self
                    .request(Method::PUT)
                    .segment(container)
                    .key(key.trim_end_matches('/'))
                    .header("x-ms-blob-type", "BlockBlob")
                    .header("x-ms-meta-hdi_isfolder", "true");
                self.send(&request).await.map(|_| ())
            }
            Err(error) => Err(error),
        }
    }

    /// Whether the blob `key` is a directory of an account with a hierarchical
    /// namespace (metadata `hdi_isfolder: true`), not a file.
    pub(crate) async fn is_directory_blob(
        &self,
        container: &str,
        key: &str,
    ) -> Result<bool, RestError> {
        let request = self
            .request(Method::HEAD)
            .segment(container)
            .key(key.trim_end_matches('/'));
        match self.send(&request).await {
            Ok(response) => Ok(response
                .header("x-ms-meta-hdi_isfolder")
                .is_some_and(|value| value.eq_ignore_ascii_case("true"))),
            Err(error) if error.status() == Some(404) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn marker_exists(
        &self,
        container: &str,
        key: &str,
    ) -> Result<bool, RestError> {
        let request = self
            .request(Method::HEAD)
            .segment(container)
            .key(&marker_key(key));
        match self.send(&request).await {
            Ok(_) => Ok(true),
            Err(error) if error.status() == Some(404) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn delete_marker(&self, container: &str, key: &str) -> Result<(), RestError> {
        let request = self
            .request(Method::DELETE)
            .segment(container)
            .key(&marker_key(key));
        match self.send(&request).await {
            Ok(_) => Ok(()),
            Err(error) if error.status() == Some(404) => Ok(()),
            // A hierarchical namespace refuses the name `key/` here too: the
            // directory is the blob `key` (empty by now: callers delete the
            // contents and the deeper folders first).
            Err(error) if is_hns_refusal(&error) => {
                let request = self
                    .request(Method::DELETE)
                    .segment(container)
                    .key(key.trim_end_matches('/'));
                match self.send(&request).await {
                    Ok(_) => Ok(()),
                    Err(error) if error.status() == Some(404) => Ok(()),
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }
}

/// The answer of a hierarchical-namespace account to a blob named `key/`.
fn is_hns_refusal(error: &RestError) -> bool {
    error.status() == Some(400) && error.code() == Some("InvalidUri")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Timeouts;

    #[test]
    fn markers_and_containers_have_their_urls() {
        let service = AzureService::new(
            Arc::new(Transport::new(&Timeouts::default()).unwrap()),
            Signer::Anonymous,
            Endpoint::parse("http://127.0.0.1:10000/devstoreaccount1").unwrap(),
        );
        assert_eq!(
            service
                .request(Method::PUT)
                .segment("data")
                .key(&marker_key("logs/2026"))
                .url(),
            "http://127.0.0.1:10000/devstoreaccount1/data/logs/2026/"
        );
        assert_eq!(
            service
                .request(Method::PUT)
                .segment("data")
                .query("restype", "container")
                .url(),
            "http://127.0.0.1:10000/devstoreaccount1/data?restype=container"
        );
        assert_eq!(
            AzureService::default_endpoint("acct")
                .unwrap()
                .host_header(),
            "acct.blob.core.windows.net"
        );
    }
}
