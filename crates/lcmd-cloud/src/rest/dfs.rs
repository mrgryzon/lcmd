//! Azure Data Lake Storage Gen2 requests over the REST layer (the dfs
//! endpoint of an account with a hierarchical namespace): file systems, real
//! directories, append-and-flush writes, ranged reads, atomic renames.
//! <https://learn.microsoft.com/en-us/rest/api/storageservices/data-lake-storage-gen2>

use std::sync::Arc;

use bytes::Bytes;
use reqwest::Method;
use serde_json::Value;

use super::azure::VERSION;
use super::hier::{HierEntry, MAX_ENTRIES};
use super::{Endpoint, MAX_PAGES, Request, Response, RestError, Signer, Transport, encode, time};

/// One storage account (its dfs endpoint).
#[derive(Debug)]
pub(crate) struct DfsService {
    transport: Arc<Transport>,
    signer: Signer,
    /// `https://account.dfs.core.windows.net`, or an emulator's endpoint.
    endpoint: Endpoint,
}

impl DfsService {
    pub(crate) fn new(transport: Arc<Transport>, signer: Signer, endpoint: Endpoint) -> Self {
        Self {
            transport,
            signer,
            endpoint,
        }
    }

    /// The default dfs endpoint of `account`.
    pub(crate) fn default_endpoint(account: &str) -> Result<Endpoint, RestError> {
        Endpoint::parse(&format!("https://{account}.dfs.core.windows.net"))
    }

    fn request(&self, method: Method) -> Request {
        Request::new(method, &self.endpoint).header("x-ms-version", VERSION)
    }

    fn path_request(&self, method: Method, filesystem: &str, path: &str) -> Request {
        self.request(method).segment(filesystem).key(path)
    }

    async fn send(&self, request: &Request) -> Result<Response, RestError> {
        self.transport.send(request, &self.signer).await
    }

    /// The names of the account's file systems (following continuations).
    pub(crate) async fn list_filesystems(&self) -> Result<Vec<String>, RestError> {
        let mut names = Vec::new();
        let mut continuation: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = self.request(Method::GET).query("resource", "account");
            if let Some(token) = &continuation {
                request = request.query("continuation", token);
            }
            let response = self.send(&request).await?;
            let document = parse_json(&response)?;
            for item in array(&document, "filesystems")? {
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    names.push(name.to_owned());
                }
            }
            if names.len() > MAX_ENTRIES {
                return Err(RestError::Invalid("too many file systems".to_owned()));
            }
            continuation = continuation_of(&response);
            if continuation.is_none() {
                return Ok(names);
            }
        }
        Err(RestError::Invalid(
            "too many pages of file systems".to_owned(),
        ))
    }

    /// Creates `filesystem`. Not retried: a retry after a lost answer would
    /// report it as existing.
    pub(crate) async fn create_filesystem(&self, filesystem: &str) -> Result<(), RestError> {
        let request = self
            .request(Method::PUT)
            .segment(filesystem)
            .query("resource", "filesystem")
            .no_retry();
        self.send(&request).await.map(|_| ())
    }

    pub(crate) async fn delete_filesystem(&self, filesystem: &str) -> Result<(), RestError> {
        let request = self
            .request(Method::DELETE)
            .segment(filesystem)
            .query("resource", "filesystem");
        self.send(&request).await.map(|_| ())
    }

    /// The entries directly inside the directory `path` of `filesystem`.
    pub(crate) async fn list(
        &self,
        filesystem: &str,
        path: &str,
    ) -> Result<Vec<HierEntry>, RestError> {
        let mut entries = Vec::new();
        let mut continuation: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = self
                .request(Method::GET)
                .segment(filesystem)
                .query("resource", "filesystem")
                .query("recursive", "false")
                .query("maxResults", "5000");
            if !path.is_empty() {
                request = request.query("directory", path);
            }
            if let Some(token) = &continuation {
                request = request.query("continuation", token);
            }
            let response = self.send(&request).await?;
            entries.extend(parse_paths(&response.body, path)?);
            if entries.len() > MAX_ENTRIES {
                return Err(RestError::Invalid("too many entries".to_owned()));
            }
            continuation = continuation_of(&response);
            if continuation.is_none() {
                return Ok(entries);
            }
        }
        Err(RestError::Invalid("too many pages of entries".to_owned()))
    }

    /// The file or directory at `path` (Get Properties).
    pub(crate) async fn stat(
        &self,
        filesystem: &str,
        path: &str,
    ) -> Result<Option<HierEntry>, RestError> {
        let request = self.path_request(Method::HEAD, filesystem, path);
        let response = match self.send(&request).await {
            Ok(response) => response,
            Err(error) if error.status() == Some(404) => return Ok(None),
            Err(error) => return Err(error),
        };
        let dir = response
            .header("x-ms-resource-type")
            .is_some_and(|kind| kind.eq_ignore_ascii_case("directory"));
        let name = path.rsplit('/').next().unwrap_or(path).to_owned();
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
                .header("last-modified")
                .and_then(time::parse_http_date),
            props: Vec::new(),
        };
        for (header, key) in [
            ("etag", "etag"),
            ("x-ms-owner", "owner"),
            ("x-ms-group", "group"),
            ("x-ms-permissions", "permissions"),
        ] {
            if let Some(value) = response.header(header) {
                entry.prop(key, value);
            }
        }
        Ok(Some(entry))
    }

    /// Creates the directory `path` (and its missing parents).
    pub(crate) async fn create_dir(&self, filesystem: &str, path: &str) -> Result<(), RestError> {
        let request = self
            .path_request(Method::PUT, filesystem, path)
            .query("resource", "directory")
            .no_retry();
        self.send(&request).await.map(|_| ())
    }

    /// Creates the empty file `path`, replacing one.
    pub(crate) async fn create_file(&self, filesystem: &str, path: &str) -> Result<(), RestError> {
        let request = self
            .path_request(Method::PUT, filesystem, path)
            .query("resource", "file");
        self.send(&request).await.map(|_| ())
    }

    /// Appends `data` at `position` (not yet visible before the flush).
    pub(crate) async fn append(
        &self,
        filesystem: &str,
        path: &str,
        position: u64,
        data: Bytes,
    ) -> Result<(), RestError> {
        let request = self
            .path_request(Method::PATCH, filesystem, path)
            .query("action", "append")
            .query("position", &position.to_string())
            .body(data);
        self.send(&request).await.map(|_| ())
    }

    /// Commits the appended data: the file is `length` bytes long.
    pub(crate) async fn flush(
        &self,
        filesystem: &str,
        path: &str,
        length: u64,
    ) -> Result<(), RestError> {
        let request = self
            .path_request(Method::PATCH, filesystem, path)
            .query("action", "flush")
            .query("position", &length.to_string())
            .query("close", "true");
        self.send(&request).await.map(|_| ())
    }

    /// The bytes `start..end` of the file.
    pub(crate) async fn read(
        &self,
        filesystem: &str,
        path: &str,
        start: u64,
        end: u64,
    ) -> Result<Bytes, RestError> {
        let request = self
            .path_request(Method::GET, filesystem, path)
            .header("range", &format!("bytes={start}-{}", end.saturating_sub(1)));
        let response = self.send(&request).await?;
        if response.body.len() as u64 > end.saturating_sub(start) {
            return Err(RestError::Invalid(
                "the answer is longer than the range asked for".to_owned(),
            ));
        }
        Ok(response.body)
    }

    /// Deletes the file or directory (a directory with everything in it when
    /// `recursive`); one that is gone counts as deleted.
    pub(crate) async fn delete(
        &self,
        filesystem: &str,
        path: &str,
        recursive: bool,
    ) -> Result<(), RestError> {
        let request = self
            .path_request(Method::DELETE, filesystem, path)
            .query("recursive", if recursive { "true" } else { "false" });
        match self.send(&request).await {
            Ok(_) => Ok(()),
            Err(error) if error.status() == Some(404) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Renames `from` to `to` (atomic, files and directories).
    pub(crate) async fn rename(
        &self,
        filesystem: &str,
        from: &str,
        to: &str,
    ) -> Result<(), RestError> {
        let source = format!("/{}/{}", encode(filesystem), encode_path(from));
        let request = self
            .path_request(Method::PUT, filesystem, to)
            .header("x-ms-rename-source", &source)
            .no_retry();
        self.send(&request).await.map(|_| ())
    }
}

/// `a/b c` as `a/b%20c`.
pub(crate) fn encode_path(path: &str) -> String {
    path.split('/').map(encode).collect::<Vec<_>>().join("/")
}

fn parse_json(response: &Response) -> Result<Value, RestError> {
    parse_value(&response.body)
}

fn parse_value(body: &[u8]) -> Result<Value, RestError> {
    serde_json::from_slice(body)
        .map_err(|_| RestError::Invalid("the answer is not valid JSON".to_owned()))
}

/// The entries of one page of a path listing of the directory `parent`.
fn parse_paths(body: &[u8], parent: &str) -> Result<Vec<HierEntry>, RestError> {
    let document = parse_value(body)?;
    Ok(array(&document, "paths")?
        .iter()
        .filter_map(|item| list_entry(item, parent))
        .collect())
}

/// The array `name` of a JSON answer; missing counts as empty (the service
/// omits an empty list).
fn array<'a>(document: &'a Value, name: &str) -> Result<&'a [Value], RestError> {
    match document.get(name) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(RestError::Invalid(format!("`{name}` is not a list"))),
    }
}

fn continuation_of(response: &Response) -> Option<String> {
    response
        .header("x-ms-continuation")
        .map(str::trim)
        .filter(|token| !token.is_empty() && token.len() <= 4096)
        .map(str::to_owned)
}

/// A JSON value the service sends as a string or a number, as an integer.
fn number(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        _ => 0,
    }
}

/// The entry of one item of a path listing of the directory `parent`; `None`
/// for an item that is not a direct child.
fn list_entry(item: &Value, parent: &str) -> Option<HierEntry> {
    let full = item.get("name")?.as_str()?;
    let name = if parent.is_empty() {
        full
    } else {
        full.strip_prefix(parent)?.strip_prefix('/')?
    };
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let dir = match item.get("isDirectory") {
        Some(Value::String(text)) => text.eq_ignore_ascii_case("true"),
        Some(Value::Bool(flag)) => *flag,
        _ => false,
    };
    let mut entry = HierEntry {
        name: name.to_owned(),
        dir,
        size: if dir {
            0
        } else {
            number(item.get("contentLength"))
        },
        modified: item
            .get("lastModified")
            .and_then(Value::as_str)
            .and_then(time::parse_http_date),
        props: Vec::new(),
    };
    for (field, key) in [
        ("etag", "etag"),
        ("owner", "owner"),
        ("group", "group"),
        ("permissions", "permissions"),
    ] {
        if let Some(text) = item.get(field).and_then(Value::as_str) {
            entry.prop(key, text);
        }
    }
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> DfsService {
        DfsService::new(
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
                .path_request(Method::PATCH, "fs", "a b/c")
                .query("action", "append")
                .query("position", "8")
                .url(),
            "http://127.0.0.1:10000/devstoreaccount1/fs/a%20b/c?action=append&position=8"
        );
        assert_eq!(
            DfsService::default_endpoint("acct").unwrap().host_header(),
            "acct.dfs.core.windows.net"
        );
        assert_eq!(encode_path("a/b c/ü"), "a/b%20c/%C3%BC");
    }

    #[test]
    fn corrupt_listings_are_errors_not_panics() {
        let good = br#"{"paths":[{"name":"d/a","contentLength":"3","isDirectory":"false"},{"name":"d/b","isDirectory":true}]}"#;
        assert_eq!(parse_paths(good, "d").unwrap().len(), 2);
        for end in 0..good.len() {
            let _ = parse_paths(&good[..end], "d");
        }
        for bad in [
            &b""[..],
            b"null",
            b"[]",
            b"{\"paths\":{}}",
            b"{\"paths\":[[[[[[]]]]]]}",
            b"{\"paths\":[{\"name\":\"d/\\u0000x\",\"contentLength\":-1}]}",
            b"\xFF\xFE",
        ] {
            let _ = parse_paths(bad, "d");
        }
        assert!(parse_paths(b"{\"paths\":3}", "d").is_err());
        // Absurd sizes and nesting do not panic (serde_json limits depth).
        let deep = "[".repeat(100_000);
        assert!(parse_paths(deep.as_bytes(), "d").is_err());
        let huge = br#"{"paths":[{"name":"d/a","contentLength":"99999999999999999999999999"}]}"#;
        assert_eq!(parse_paths(huge, "d").unwrap()[0].size, 0);
    }

    #[test]
    fn listings_become_entries() {
        let document: Value = serde_json::from_str(
            r#"{"paths":[
              {"name":"dir/sub","isDirectory":"true","lastModified":"Fri, 26 Jun 2015 23:39:12 GMT","etag":"\"0x1\"","owner":"$superuser","group":"$superuser","permissions":"rwxr-x---"},
              {"name":"dir/a.txt","contentLength":"12","lastModified":"Fri, 26 Jun 2015 23:39:12 GMT"},
              {"name":"dir/n.bin","contentLength":7},
              {"name":"dir/deep/x","contentLength":"1"},
              {"name":"other/y"},
              {"name":"dir"},
              {"name":5},
              {"nothing":true}
            ]}"#,
        )
        .unwrap();
        let entries: Vec<_> = array(&document, "paths")
            .unwrap()
            .iter()
            .filter_map(|item| list_entry(item, "dir"))
            .collect();
        assert_eq!(entries.len(), 3);
        assert!(entries[0].dir && entries[0].name == "sub");
        assert_eq!(entries[0].props.len(), 4);
        assert_eq!(entries[0].props[0], ("etag", "0x1".to_owned()));
        assert_eq!(entries[1].size, 12);
        assert!(entries[1].modified.is_some());
        assert_eq!(entries[2].size, 7);
        // The root lists full names.
        assert_eq!(
            list_entry(&document["paths"][1], "").map(|entry| entry.name),
            None
        );
        assert!(array(&serde_json::json!({"paths": 3}), "paths").is_err());
        assert_eq!(array(&serde_json::json!({}), "paths").unwrap().len(), 0);
    }
}
