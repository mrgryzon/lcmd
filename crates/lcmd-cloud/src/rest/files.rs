//! Azure Files requests over the REST layer (the File REST API on the
//! `file` endpoint, never SMB): shares, directories, files written in ranges
//! of at most 4 MiB, ranged reads, renames.
//! <https://learn.microsoft.com/en-us/rest/api/storageservices/file-service-rest-api>

use std::sync::Arc;

use bytes::Bytes;
use reqwest::Method;

use super::azure::VERSION;
use super::hier::{HierEntry, MAX_ENTRIES, join};
use super::{Endpoint, MAX_PAGES, Request, Response, RestError, Signer, Transport, time, xml};

/// The largest range one Put Range may write.
pub(crate) const MAX_RANGE: usize = 4 * 1024 * 1024;

/// One storage account (its File endpoint).
#[derive(Debug)]
pub(crate) struct FilesService {
    transport: Arc<Transport>,
    signer: Signer,
    /// `https://account.file.core.windows.net`, or an emulator's endpoint.
    endpoint: Endpoint,
}

const ENTRY_FIELDS: &[&[&str]] = &[
    &["Name"],
    &["Properties", "Content-Length"],
    &["Properties", "LastWriteTime"],
    &["Properties", "Last-Modified"],
    &["Properties", "Etag"],
];

impl FilesService {
    pub(crate) fn new(transport: Arc<Transport>, signer: Signer, endpoint: Endpoint) -> Self {
        Self {
            transport,
            signer,
            endpoint,
        }
    }

    /// The default File endpoint of `account`.
    pub(crate) fn default_endpoint(account: &str) -> Result<Endpoint, RestError> {
        Endpoint::parse(&format!("https://{account}.file.core.windows.net"))
    }

    fn request(&self, method: Method) -> Request {
        let request = Request::new(method, &self.endpoint).header("x-ms-version", VERSION);
        // Azure Files accepts an OAuth token only with a declared intent.
        if matches!(self.signer, Signer::AzureProvider(_)) {
            request.header("x-ms-file-request-intent", "backup")
        } else {
            request
        }
    }

    fn path_request(&self, method: Method, share: &str, path: &str) -> Request {
        self.request(method).segment(share).key(path)
    }

    async fn send(&self, request: &Request) -> Result<Response, RestError> {
        self.transport.send(request, &self.signer).await
    }

    /// The names of the account's shares (following markers).
    pub(crate) async fn list_shares(&self) -> Result<Vec<String>, RestError> {
        let mut names = Vec::new();
        let mut marker: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = self.request(Method::GET).query("comp", "list");
            if let Some(marker) = &marker {
                request = request.query("marker", marker);
            }
            let response = self.send(&request).await?;
            names.extend(
                xml::texts(
                    &response.body,
                    &["EnumerationResults", "Shares", "Share", "Name"],
                )
                .map_err(|problem| RestError::Invalid(problem.0))?,
            );
            if names.len() > xml::MAX_ITEMS {
                return Err(RestError::Invalid("too many shares".to_owned()));
            }
            marker = next_marker(&response)?;
            if marker.is_none() {
                return Ok(names);
            }
        }
        Err(RestError::Invalid("too many pages of shares".to_owned()))
    }

    /// Creates `share`. Not retried: a retry after a lost answer would report
    /// it as existing.
    pub(crate) async fn create_share(&self, share: &str) -> Result<(), RestError> {
        let request = self
            .request(Method::PUT)
            .segment(share)
            .query("restype", "share")
            .no_retry();
        self.send(&request).await.map(|_| ())
    }

    /// Deletes `share` with everything in it (and its snapshots).
    pub(crate) async fn delete_share(&self, share: &str) -> Result<(), RestError> {
        let request = self
            .request(Method::DELETE)
            .segment(share)
            .query("restype", "share")
            .header("x-ms-delete-snapshots", "include");
        self.send(&request).await.map(|_| ())
    }

    /// The entries directly inside the directory `path` of `share`.
    pub(crate) async fn list(&self, share: &str, path: &str) -> Result<Vec<HierEntry>, RestError> {
        let mut entries = Vec::new();
        let mut marker: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = self
                .path_request(Method::GET, share, path)
                .query("restype", "directory")
                .query("comp", "list")
                .query("include", "Timestamps,ETag")
                .query("maxresults", "5000")
                .header("x-ms-file-extended-info", "true");
            if let Some(marker) = &marker {
                request = request.query("marker", marker);
            }
            let response = self.send(&request).await?;
            for (kind, dir) in [("File", false), ("Directory", true)] {
                let records = xml::records(
                    &response.body,
                    &["EnumerationResults", "Entries", kind],
                    ENTRY_FIELDS,
                )
                .map_err(|problem| RestError::Invalid(problem.0))?;
                for record in records {
                    if let Some(entry) = list_entry(&record, dir) {
                        entries.push(entry);
                    }
                }
            }
            if entries.len() > MAX_ENTRIES {
                return Err(RestError::Invalid("too many entries".to_owned()));
            }
            marker = next_marker(&response)?;
            if marker.is_none() {
                return Ok(entries);
            }
        }
        Err(RestError::Invalid("too many pages of entries".to_owned()))
    }

    /// The file or directory at `path`: Get File Properties, then (when the
    /// path is no file) Get Directory Properties.
    pub(crate) async fn stat(
        &self,
        share: &str,
        path: &str,
    ) -> Result<Option<HierEntry>, RestError> {
        let name = path.rsplit('/').next().unwrap_or(path).to_owned();
        match self
            .send(&self.path_request(Method::HEAD, share, path))
            .await
        {
            Ok(response) => return Ok(Some(properties(&response, name, false))),
            Err(error) if is_missing_or_other_type(&error) => {}
            Err(error) => return Err(error),
        }
        let request = self
            .path_request(Method::HEAD, share, path)
            .query("restype", "directory");
        match self.send(&request).await {
            Ok(response) => Ok(Some(properties(&response, name, true))),
            Err(error) if is_missing_or_other_type(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn create_dir(&self, share: &str, path: &str) -> Result<(), RestError> {
        let request = with_new_attributes(
            self.path_request(Method::PUT, share, path)
                .query("restype", "directory"),
        )
        .no_retry();
        self.send(&request).await.map(|_| ())
    }

    /// Creates the empty file `path`, replacing one.
    pub(crate) async fn create_file(&self, share: &str, path: &str) -> Result<(), RestError> {
        let request = with_new_attributes(self.path_request(Method::PUT, share, path))
            .header("x-ms-type", "file")
            .header("x-ms-content-length", "0");
        self.send(&request).await.map(|_| ())
    }

    /// Writes `data` (at most [`MAX_RANGE`]) at `offset`, growing the file to
    /// end there first (its final size is unknown while it is written).
    pub(crate) async fn put_range(
        &self,
        share: &str,
        path: &str,
        offset: u64,
        data: Bytes,
    ) -> Result<(), RestError> {
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > MAX_RANGE {
            return Err(RestError::Invalid("the range is too large".to_owned()));
        }
        let end = offset + data.len() as u64;
        let resize = self
            .path_request(Method::PUT, share, path)
            .query("comp", "properties")
            .header("x-ms-content-length", &end.to_string())
            .header("x-ms-file-attributes", "preserve")
            .header("x-ms-file-creation-time", "preserve")
            .header("x-ms-file-last-write-time", "preserve")
            .header("x-ms-file-permission", "preserve");
        self.send(&resize).await?;
        let request = self
            .path_request(Method::PUT, share, path)
            .query("comp", "range")
            .header("x-ms-range", &format!("bytes={offset}-{}", end - 1))
            .header("x-ms-write", "update")
            .body(data);
        self.send(&request).await.map(|_| ())
    }

    /// The bytes `start..end` of the file.
    pub(crate) async fn read(
        &self,
        share: &str,
        path: &str,
        start: u64,
        end: u64,
    ) -> Result<Bytes, RestError> {
        let request = self.path_request(Method::GET, share, path).header(
            "x-ms-range",
            &format!("bytes={start}-{}", end.saturating_sub(1)),
        );
        let response = self.send(&request).await?;
        if response.body.len() as u64 > end.saturating_sub(start) {
            return Err(RestError::Invalid(
                "the answer is longer than the range asked for".to_owned(),
            ));
        }
        Ok(response.body)
    }

    /// Deletes the file or directory at `path`; a directory with everything in
    /// it when `recursive` (the service only deletes empty ones, so the tree
    /// is walked). A path that is gone counts as deleted.
    pub(crate) async fn delete(
        &self,
        share: &str,
        path: &str,
        dir: bool,
        recursive: bool,
    ) -> Result<(), RestError> {
        if !dir {
            return self.delete_one(share, path, false).await;
        }
        if recursive {
            let mut pending = vec![path.to_owned()];
            let mut folders = Vec::new();
            while let Some(folder) = pending.pop() {
                let entries = match self.list(share, &folder).await {
                    Ok(entries) => entries,
                    Err(error) if error.status() == Some(404) => continue,
                    Err(error) => return Err(error),
                };
                for entry in entries {
                    let child = join(&folder, &entry.name);
                    if entry.dir {
                        pending.push(child);
                    } else {
                        self.delete_one(share, &child, false).await?;
                    }
                }
                folders.push(folder);
                if folders.len() > MAX_ENTRIES {
                    return Err(RestError::Invalid("too many folders".to_owned()));
                }
            }
            // Children were found after their parent: delete in reverse.
            for folder in folders.into_iter().rev() {
                self.delete_one(share, &folder, true).await?;
            }
            return Ok(());
        }
        self.delete_one(share, path, true).await
    }

    async fn delete_one(&self, share: &str, path: &str, dir: bool) -> Result<(), RestError> {
        let mut request = self.path_request(Method::DELETE, share, path);
        if dir {
            request = request.query("restype", "directory");
        }
        match self.send(&request).await {
            Ok(_) => Ok(()),
            Err(error) if error.status() == Some(404) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Renames `from` to `to` (Rename File and Rename Directory; atomic).
    pub(crate) async fn rename(
        &self,
        share: &str,
        from: &str,
        to: &str,
        dir: bool,
    ) -> Result<(), RestError> {
        // The real service wants the full URL of the source (a path such as
        // `/share/dir/file` answers 400 InvalidHeaderValue, naming the header
        // `x-ms-copy-source`); it must be on the same account.
        let source = self.path_request(Method::GET, share, from).url();
        let mut request = self
            .path_request(Method::PUT, share, to)
            .query("comp", "rename")
            .header("x-ms-file-rename-source", &source)
            .header("x-ms-file-rename-replace-if-exists", "false")
            .no_retry();
        if dir {
            request = request.query("restype", "directory");
        }
        self.send(&request).await.map(|_| ())
    }
}

/// The headers Create File and Create Directory need (SMB shares): default
/// attributes, now as the times, the permissions of the parent.
fn with_new_attributes(request: Request) -> Request {
    request
        .header("x-ms-file-attributes", "None")
        .header("x-ms-file-creation-time", "now")
        .header("x-ms-file-last-write-time", "now")
        .header("x-ms-file-permission", "inherit")
}

/// A path that does not exist, or exists as the other kind (a directory asked
/// for as a file and the reverse).
fn is_missing_or_other_type(error: &RestError) -> bool {
    error.status() == Some(404) || error.code() == Some("ResourceTypeMismatch")
}

fn next_marker(response: &Response) -> Result<Option<String>, RestError> {
    Ok(
        xml::first_text(&response.body, &["EnumerationResults", "NextMarker"])
            .map_err(|problem| RestError::Invalid(problem.0))?
            .filter(|marker| !marker.is_empty() && marker.len() <= 4096),
    )
}

fn properties(response: &Response, name: String, dir: bool) -> HierEntry {
    let mut entry = HierEntry {
        name,
        dir,
        size: if dir {
            0
        } else {
            response
                .header("content-length")
                .and_then(|text| text.trim().parse().ok())
                .unwrap_or(0)
        },
        modified: response
            .header("x-ms-file-last-write-time")
            .and_then(time::parse_iso)
            .or_else(|| {
                response
                    .header("last-modified")
                    .and_then(time::parse_http_date)
            }),
        props: Vec::new(),
    };
    if let Some(etag) = response.header("etag") {
        entry.prop("etag", etag);
    }
    entry
}

/// The entry of one listed record (see `ENTRY_FIELDS`).
fn list_entry(record: &[Option<String>], dir: bool) -> Option<HierEntry> {
    let name = record.first()?.as_deref()?;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let mut entry = HierEntry {
        name: name.to_owned(),
        dir,
        size: if dir {
            0
        } else {
            record
                .get(1)
                .and_then(|text| text.as_deref())
                .and_then(|text| text.trim().parse().ok())
                .unwrap_or(0)
        },
        modified: record
            .get(2)
            .and_then(|text| text.as_deref())
            .and_then(time::parse_iso)
            .or_else(|| {
                record
                    .get(3)
                    .and_then(|text| text.as_deref())
                    .and_then(time::parse_http_date)
            }),
        props: Vec::new(),
    };
    if let Some(etag) = record.get(4).and_then(|text| text.as_deref()) {
        entry.prop("etag", etag);
    }
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> FilesService {
        FilesService::new(
            Arc::new(Transport::new(&crate::config::Timeouts::default()).unwrap()),
            Signer::Anonymous,
            Endpoint::parse("http://127.0.0.1:10000/devstoreaccount1").unwrap(),
        )
    }

    #[test]
    fn requests_have_their_urls() {
        let service = service();
        assert_eq!(
            service
                .path_request(Method::PUT, "share", "a b/c")
                .query("comp", "rename")
                .url(),
            "http://127.0.0.1:10000/devstoreaccount1/share/a%20b/c?comp=rename"
        );
        assert_eq!(
            FilesService::default_endpoint("acct")
                .unwrap()
                .host_header(),
            "acct.file.core.windows.net"
        );
    }

    #[test]
    fn listed_records_become_entries() {
        let body = br#"<?xml version="1.0" encoding="utf-8"?>
<EnumerationResults ServiceEndpoint="https://a.file.core.windows.net/" ShareName="s" DirectoryPath="d">
 <Marker /><MaxResults>5000</MaxResults>
 <Entries>
  <File><Name>a.txt</Name><FileId>1</FileId><Properties><Content-Length>12</Content-Length><LastWriteTime>2026-03-10T13:41:25.6073473Z</LastWriteTime><Etag>"0x8D"</Etag></Properties></File>
  <File><Name>bad/name</Name></File>
  <File><Name>plain</Name><Properties><Content-Length>3</Content-Length></Properties></File>
  <Directory><Name>sub</Name><Properties><Last-Modified>Fri, 26 Jun 2015 23:39:12 GMT</Last-Modified></Properties></Directory>
 </Entries>
 <NextMarker />
</EnumerationResults>"#;
        let files = xml::records(
            body,
            &["EnumerationResults", "Entries", "File"],
            ENTRY_FIELDS,
        )
        .unwrap();
        let entries: Vec<_> = files
            .iter()
            .filter_map(|record| list_entry(record, false))
            .collect();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].size, 12);
        assert!(entries[0].modified.is_some());
        assert_eq!(entries[0].props, [("etag", "0x8D".to_owned())]);
        assert_eq!(entries[1].modified, None);
        let dirs = xml::records(
            body,
            &["EnumerationResults", "Entries", "Directory"],
            ENTRY_FIELDS,
        )
        .unwrap();
        let sub = list_entry(&dirs[0], true).unwrap();
        assert!(sub.dir && sub.modified.is_some());
    }
}
