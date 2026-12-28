//! Stateful fake servers of the Data Lake (dfs), File and (just enough of the)
//! Blob services for tests:
//! just enough of both REST APIs to run whole flows, with the behaviours the
//! backend relies on (continuations, error codes, required headers) and a
//! check of every request's Shared Key signature (the string to sign is
//! rebuilt from what arrived on the wire).

#![allow(clippy::too_many_lines, clippy::format_push_string)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, Read as _, Write as _};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use bytes::Bytes;
use reqwest::Method;

use super::{Endpoint, Request, shared_key, time};

/// The account name the fake knows.
pub(crate) const ACCOUNT: &str = "fakeacct";
/// The account key (base64) the fake knows.
pub(crate) fn key_text() -> String {
    base64::engine::general_purpose::STANDARD.encode(b"lcmd-fake-account-key")
}
/// A shared access signature the fake accepts.
pub(crate) const SAS: &str = "sv=2023-11-03&sp=rwdl&sig=FAKE-SAS-SECRET";

/// How many entries a listing page holds (small, to exercise continuations).
const PAGE: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Flavor {
    Dfs,
    Files,
    /// Blob Storage of an account without a hierarchical namespace: a folder
    /// is the empty blob `key/`.
    Blob,
    /// Blob Storage of an account with a hierarchical namespace: a blob named
    /// `key/` is refused (400 `InvalidUri`), a folder is the blob `key` with the
    /// metadata `hdi_isfolder: true`, and a directory with contents cannot be
    /// deleted.
    BlobHns,
}

#[derive(Clone, Debug, Default)]
struct Node {
    dir: bool,
    data: Vec<u8>,
    /// Appended but not flushed (Data Lake).
    pending: Vec<u8>,
}

#[derive(Default)]
struct State {
    containers: BTreeSet<String>,
    /// `container/path` → node.
    nodes: BTreeMap<String, Node>,
    /// `METHOD /path?query` of every request, in order.
    log: Vec<String>,
    /// Requests whose signature did not verify.
    bad_signatures: usize,
    /// An answer to give to every request instead (status, body).
    forced: Option<(u16, Vec<u8>)>,
}

/// A running fake.
pub(crate) struct Fake {
    pub(crate) endpoint: String,
    state: Arc<Mutex<State>>,
}

struct Incoming {
    method: String,
    raw: String,
    segments: Vec<String>,
    query: Vec<(String, String)>,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl Incoming {
    fn q(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
    fn h(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
    /// The path below the container.
    fn path(&self) -> String {
        self.segments[1.min(self.segments.len())..].join("/")
    }
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn answer(status: u16) -> Answer {
    Answer {
        status,
        headers: Vec::new(),
        body: Vec::new(),
    }
}

fn error_answer(status: u16, code: &str) -> Answer {
    Answer {
        status,
        headers: vec![("x-ms-error-code".to_owned(), code.to_owned())],
        body: format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><Error><Code>{code}</Code><Message>fake {code}</Message></Error>"
        )
        .into_bytes(),
    }
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(value) = text
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(value);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Fake {
    pub(crate) fn start(flavor: Flavor) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = format!("http://{}", listener.local_addr().expect("address"));
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let base = endpoint.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                serve(stream, flavor, &base, &shared);
            }
        });
        Self { endpoint, state }
    }

    pub(crate) fn with<T>(&self, action: impl FnOnce(&mut Vec<String>) -> T) -> T {
        action(&mut self.state.lock().expect("state").log)
    }

    pub(crate) fn log(&self) -> Vec<String> {
        self.with(|log| log.clone())
    }

    pub(crate) fn bad_signatures(&self) -> usize {
        self.state.lock().expect("state").bad_signatures
    }

    /// Answers every request with this status and body from now on.
    pub(crate) fn force(&self, status: u16, body: &[u8]) {
        self.state.lock().expect("state").forced = Some((status, body.to_vec()));
    }

    pub(crate) fn unforce(&self) {
        self.state.lock().expect("state").forced = None;
    }

    /// Whether a file or folder `container/path` exists.
    pub(crate) fn has(&self, full: &str) -> bool {
        self.state.lock().expect("state").nodes.contains_key(full)
    }

    pub(crate) fn content(&self, full: &str) -> Option<Vec<u8>> {
        self.state
            .lock()
            .expect("state")
            .nodes
            .get(full)
            .map(|node| node.data.clone())
    }

    /// Whether the directory (hierarchical namespace) or folder marker `full`
    /// is there as a folder.
    pub(crate) fn is_directory(&self, full: &str) -> bool {
        self.state
            .lock()
            .expect("state")
            .nodes
            .get(full)
            .is_some_and(|node| node.dir)
    }

    /// Every stored name, sorted (`container/key`).
    pub(crate) fn names(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("state")
            .nodes
            .keys()
            .cloned()
            .collect()
    }

    /// Stores the blob `full` (`container/key`) with `data`.
    pub(crate) fn add_blob(&self, full: &str, data: &[u8]) {
        self.state.lock().expect("state").nodes.insert(
            full.to_owned(),
            Node {
                dir: false,
                data: data.to_vec(),
                pending: Vec::new(),
            },
        );
    }

    pub(crate) fn add_container(&self, name: &str) {
        self.state
            .lock()
            .expect("state")
            .containers
            .insert(name.to_owned());
    }

    pub(crate) fn add_file(&self, full: &str, data: &[u8]) {
        let mut state = self.state.lock().expect("state");
        let mut parent = String::new();
        let parts: Vec<&str> = full.split('/').collect();
        state.containers.insert(parts[0].to_owned());
        for (index, part) in parts.iter().enumerate().skip(1) {
            parent = if parent.is_empty() {
                format!("{}/{part}", parts[0])
            } else {
                format!("{parent}/{part}")
            };
            let last = index == parts.len() - 1;
            state.nodes.entry(parent.clone()).or_insert_with(|| Node {
                dir: !last,
                data: if last { data.to_vec() } else { Vec::new() },
                pending: Vec::new(),
            });
        }
    }
}

fn serve(mut stream: std::net::TcpStream, flavor: Flavor, base: &str, state: &Arc<Mutex<State>>) {
    let Ok(clone) = stream.try_clone() else {
        return;
    };
    let mut reader = std::io::BufReader::new(clone);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let raw = parts.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let (path_part, query_part) = raw.split_once('?').unwrap_or((&raw, ""));
    let incoming = Incoming {
        method,
        segments: path_part
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(decode)
            .collect(),
        query: query_part
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (decode(name), decode(value))
            })
            .collect(),
        headers,
        body,
        raw,
    };
    let reply = {
        let mut state = state.lock().expect("state");
        state
            .log
            .push(format!("{} {}", incoming.method, incoming.raw));
        // `object_store` signs its Blob requests its own way: for the Blob
        // flavors only a Shared Key header of the account is required.
        let blob_flavor = matches!(flavor, Flavor::Blob | Flavor::BlobHns);
        let allowed = if blob_flavor {
            incoming
                .h("authorization")
                .is_some_and(|value| value.starts_with(&format!("SharedKey {ACCOUNT}:")))
        } else {
            authorized(&incoming, base)
        };
        if !allowed {
            state.bad_signatures += 1;
            error_answer(403, "AuthenticationFailed")
        } else if let Some((status, body)) = state.forced.clone() {
            Answer {
                status,
                headers: Vec::new(),
                body,
            }
        } else {
            match flavor {
                Flavor::Dfs => dfs(&mut state, &incoming),
                Flavor::Files => files(&mut state, &incoming),
                Flavor::Blob => blob(&mut state, &incoming, false),
                Flavor::BlobHns => blob(&mut state, &incoming, true),
            }
        }
    };
    let mut head = format!("HTTP/1.1 {} X\r\nConnection: close\r\n", reply.status);
    let mut has_length = false;
    for (name, value) in &reply.headers {
        has_length |= name.eq_ignore_ascii_case("content-length");
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has_length {
        head.push_str(&format!("Content-Length: {}\r\n", reply.body.len()));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    if incoming.method != "HEAD" {
        let _ = stream.write_all(&reply.body);
    }
}

/// Verifies the Shared Key signature of a request as it arrived; SAS
/// requests must carry the known signature.
fn authorized(incoming: &Incoming, base: &str) -> bool {
    if incoming.q("sig").is_some() {
        return incoming.q("sig") == Some("FAKE-SAS-SECRET");
    }
    let Some(authorization) = incoming.h("authorization") else {
        return false;
    };
    let Ok(method) = Method::from_bytes(incoming.method.as_bytes()) else {
        return false;
    };
    let Ok(endpoint) = Endpoint::parse(base) else {
        return false;
    };
    let mut request = Request::new(method, &endpoint);
    request.path.clone_from(&incoming.segments);
    request.query.clone_from(&incoming.query);
    for (name, value) in &incoming.headers {
        if name != "authorization" {
            request.set_header(name, value);
        }
    }
    request.body = Bytes::from(incoming.body.clone());
    let key = base64::engine::general_purpose::STANDARD
        .decode(key_text())
        .unwrap_or_default();
    let expected = format!(
        "SharedKey {ACCOUNT}:{}",
        shared_key::signature(&key, &shared_key::string_to_sign(&request, ACCOUNT))
    );
    // The date must be one the client's clock made.
    incoming
        .h("x-ms-date")
        .and_then(time::parse_http_date)
        .is_some()
        && authorization == expected
}

fn last_name(full: &str) -> &str {
    full.rsplit('/').next().unwrap_or(full)
}

/// The direct children of `prefix` (`container/dir`).
fn children<'a>(state: &'a State, prefix: &str) -> Vec<(&'a String, &'a Node)> {
    let start = format!("{prefix}/");
    state
        .nodes
        .iter()
        .filter(|(name, _)| {
            name.strip_prefix(&start)
                .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
        })
        .collect()
}

fn range_of(incoming: &Incoming, name: &str, length: usize) -> Option<(usize, usize)> {
    let spec = incoming.h(name)?.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    let start: usize = start.parse().ok()?;
    let end: usize = end.parse().ok()?;
    (start <= end && start < length.max(1)).then_some((start, end.min(length.saturating_sub(1))))
}

fn json_page(items: &[String], key: &str, next: Option<usize>) -> Answer {
    let mut reply = answer(200);
    reply.body = format!("{{\"{key}\":[{}]}}", items.join(",")).into_bytes();
    reply
        .headers
        .push(("content-type".to_owned(), "application/json".to_owned()));
    if let Some(next) = next {
        reply
            .headers
            .push(("x-ms-continuation".to_owned(), next.to_string()));
    }
    reply
}

fn page<T: Clone>(items: &[T], from: usize) -> (Vec<T>, Option<usize>) {
    let end = (from + PAGE).min(items.len());
    (
        items.get(from..end).unwrap_or_default().to_vec(),
        (end < items.len()).then_some(end),
    )
}

fn dfs(state: &mut State, incoming: &Incoming) -> Answer {
    let Some(container) = incoming.segments.first().cloned() else {
        // The account level.
        let names: Vec<String> = state.containers.iter().cloned().collect();
        let from = incoming
            .q("continuation")
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let (names, next) = page(&names, from);
        let items: Vec<String> = names
            .iter()
            .map(|name| {
                format!(
                    "{{\"name\":\"{name}\",\"lastModified\":\"Fri, 26 Jun 2015 23:39:12 GMT\"}}"
                )
            })
            .collect();
        return json_page(&items, "filesystems", next);
    };
    let path = incoming.path();
    let full = if path.is_empty() {
        container.clone()
    } else {
        format!("{container}/{path}")
    };
    if incoming.segments.len() == 1 {
        return match (incoming.method.as_str(), incoming.q("resource")) {
            ("PUT", Some("filesystem")) => {
                if state.containers.insert(container) {
                    answer(201)
                } else {
                    error_answer(409, "FilesystemAlreadyExists")
                }
            }
            ("DELETE", Some("filesystem")) => {
                if state.containers.remove(&container) {
                    state
                        .nodes
                        .retain(|name, _| !name.starts_with(&format!("{container}/")));
                    answer(202)
                } else {
                    error_answer(404, "FilesystemNotFound")
                }
            }
            ("GET", Some("filesystem")) => {
                if !state.containers.contains(&container) {
                    return error_answer(404, "FilesystemNotFound");
                }
                let directory = incoming.q("directory").unwrap_or_default();
                let prefix = if directory.is_empty() {
                    container.clone()
                } else {
                    format!("{container}/{directory}")
                };
                if !directory.is_empty() && !state.nodes.get(&prefix).is_some_and(|node| node.dir) {
                    return error_answer(404, "PathNotFound");
                }
                let all: Vec<(String, Node)> = children(state, &prefix)
                    .into_iter()
                    .map(|(name, node)| (name.clone(), node.clone()))
                    .collect();
                let from = incoming
                    .q("continuation")
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(0);
                let (slice, next) = page(&all, from);
                let items: Vec<String> = slice
                    .iter()
                    .map(|(name, node)| {
                        let inner = name.strip_prefix(&format!("{container}/")).unwrap_or(name);
                        if node.dir {
                            format!("{{\"name\":\"{inner}\",\"isDirectory\":\"true\",\"lastModified\":\"Fri, 26 Jun 2015 23:39:12 GMT\",\"etag\":\"\\\"0x1\\\"\",\"owner\":\"$superuser\",\"group\":\"$superuser\",\"permissions\":\"rwxr-x---\"}}")
                        } else {
                            format!("{{\"name\":\"{inner}\",\"contentLength\":\"{}\",\"lastModified\":\"Fri, 26 Jun 2015 23:39:12 GMT\",\"etag\":\"\\\"0x2\\\"\",\"owner\":\"$superuser\",\"permissions\":\"rw-r-----\"}}", node.data.len())
                        }
                    })
                    .collect();
                json_page(&items, "paths", next)
            }
            _ => error_answer(400, "InvalidQueryParameterValue"),
        };
    }
    if !state.containers.contains(&container) {
        return error_answer(404, "FilesystemNotFound");
    }
    match incoming.method.as_str() {
        "HEAD" => match state.nodes.get(&full) {
            None => error_answer(404, "PathNotFound"),
            Some(node) => {
                let mut reply = answer(200);
                reply.headers = vec![
                    (
                        "x-ms-resource-type".to_owned(),
                        if node.dir { "directory" } else { "file" }.to_owned(),
                    ),
                    ("content-length".to_owned(), node.data.len().to_string()),
                    (
                        "last-modified".to_owned(),
                        "Fri, 26 Jun 2015 23:39:12 GMT".to_owned(),
                    ),
                    ("etag".to_owned(), "\"0x3\"".to_owned()),
                    ("x-ms-owner".to_owned(), "$superuser".to_owned()),
                    ("x-ms-permissions".to_owned(), "rwxr-x---".to_owned()),
                ];
                reply
            }
        },
        "PUT" if incoming.h("x-ms-rename-source").is_some() => {
            let source = decode(incoming.h("x-ms-rename-source").unwrap_or_default());
            let source = source.trim_start_matches('/').to_owned();
            if !state.nodes.contains_key(&source) {
                return error_answer(404, "SourcePathNotFound");
            }
            state.nodes.retain(|name, _| name != &full);
            let moved: Vec<(String, Node)> = state
                .nodes
                .iter()
                .filter(|(name, _)| **name == source || name.starts_with(&format!("{source}/")))
                .map(|(name, node)| (name.clone(), node.clone()))
                .collect();
            for (name, node) in moved {
                state.nodes.remove(&name);
                let target = format!("{full}{}", &name[source.len()..]);
                state.nodes.insert(target, node);
            }
            answer(201)
        }
        "PUT" => {
            let dir = incoming.q("resource") == Some("directory");
            // Parents are created as needed.
            let parts: Vec<&str> = full.split('/').collect();
            for end in 2..parts.len() {
                state
                    .nodes
                    .entry(parts[..end].join("/"))
                    .or_insert_with(|| Node {
                        dir: true,
                        ..Node::default()
                    });
            }
            state.nodes.insert(
                full,
                Node {
                    dir,
                    ..Node::default()
                },
            );
            answer(201)
        }
        "PATCH" => {
            let position: usize = incoming
                .q("position")
                .and_then(|p| p.parse().ok())
                .unwrap_or(usize::MAX);
            let Some(node) = state.nodes.get_mut(&full) else {
                return error_answer(404, "PathNotFound");
            };
            match incoming.q("action") {
                Some("append") => {
                    if position != node.pending.len() {
                        return error_answer(400, "InvalidFlushPosition");
                    }
                    node.pending.extend_from_slice(&incoming.body);
                    answer(202)
                }
                Some("flush") => {
                    if position != node.pending.len() {
                        return error_answer(400, "InvalidFlushPosition");
                    }
                    node.data = std::mem::take(&mut node.pending);
                    answer(200)
                }
                _ => error_answer(400, "InvalidQueryParameterValue"),
            }
        }
        "GET" => match state.nodes.get(&full) {
            None => error_answer(404, "PathNotFound"),
            Some(node) if node.dir => error_answer(400, "InvalidResourceName"),
            Some(node) => {
                let mut reply = answer(206);
                if let Some((start, end)) = range_of(incoming, "range", node.data.len()) {
                    reply.body = node.data[start..=end].to_vec();
                } else {
                    reply.status = 200;
                    reply.body = node.data.clone();
                }
                reply
            }
        },
        "DELETE" => {
            let Some(node) = state.nodes.get(&full) else {
                return error_answer(404, "PathNotFound");
            };
            let has_children = node.dir && !children(state, &full).is_empty();
            if has_children && incoming.q("recursive") != Some("true") {
                return error_answer(409, "DirectoryNotEmpty");
            }
            state
                .nodes
                .retain(|name, _| name != &full && !name.starts_with(&format!("{full}/")));
            answer(200)
        }
        _ => error_answer(400, "UnsupportedHttpVerb"),
    }
}

/// A blob's headers (also the metadata of a directory blob).
fn blob_headers(node: &Node) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Length".to_owned(), node.data.len().to_string()),
        (
            "Last-Modified".to_owned(),
            "Wed, 01 Jan 2025 00:00:00 GMT".to_owned(),
        ),
        ("ETag".to_owned(), "\"0x8DCFAKE\"".to_owned()),
        ("x-ms-blob-type".to_owned(), "BlockBlob".to_owned()),
    ];
    if node.dir {
        headers.push(("x-ms-meta-hdi_isfolder".to_owned(), "true".to_owned()));
    }
    headers
}

/// Deletes `full` (a blob, or on a hierarchical namespace a directory) as
/// Delete Blob does; the status to answer.
fn blob_delete(state: &mut State, full: &str, hns: bool) -> Answer {
    if hns && full.ends_with('/') {
        return error_answer(400, "InvalidUri");
    }
    match state.nodes.get(full) {
        None => error_answer(404, "BlobNotFound"),
        Some(node) if hns && node.dir => {
            let inside = format!("{full}/");
            if state.nodes.keys().any(|name| name.starts_with(&inside)) {
                error_answer(409, "DirectoryIsNotEmpty")
            } else {
                state.nodes.remove(full);
                answer(202)
            }
        }
        Some(_) => {
            state.nodes.remove(full);
            answer(202)
        }
    }
}

/// Just enough of Blob Storage: put (with `hdi_isfolder` metadata), copy,
/// head, get, delete (also the batch of `object_store`), and listings with a
/// delimiter or flat.
fn blob(state: &mut State, incoming: &Incoming, hns: bool) -> Answer {
    let Some(container) = incoming.segments.first().cloned() else {
        return error_answer(400, "InvalidUri");
    };
    state.containers.insert(container.clone());
    let full = format!("{container}/{}", incoming.path());
    // A trailing slash in the URL is lost by the path split: look at the raw.
    let raw_path = incoming.raw.split('?').next().unwrap_or_default();
    let full = if raw_path.ends_with('/') && incoming.segments.len() > 1 {
        format!("{full}/")
    } else {
        full
    };
    match (incoming.method.as_str(), incoming.q("comp")) {
        ("POST", Some("batch")) => {
            let text = String::from_utf8_lossy(&incoming.body).into_owned();
            let boundary = "batchresponse_fake";
            let mut body = String::new();
            let mut id = 0;
            for line in text.lines() {
                let Some(rest) = line.strip_prefix("DELETE ") else {
                    continue;
                };
                let target = decode(rest.split_whitespace().next().unwrap_or_default());
                let target = target.trim_start_matches('/').to_owned();
                let reply = blob_delete(state, &target, hns);
                let (code, reason) = match reply.status {
                    202 => (202, "Accepted"),
                    404 => (404, "Not Found"),
                    other => (other, "Error"),
                };
                body.push_str(&format!(
                    "--{boundary}\r\nContent-Type: application/http\r\nContent-ID: {id}\r\n\r\nHTTP/1.1 {code} {reason}\r\nx-ms-request-id: fake\r\n\r\n"
                ));
                id += 1;
            }
            body.push_str(&format!("--{boundary}--\r\n"));
            Answer {
                status: 202,
                headers: vec![(
                    "Content-Type".to_owned(),
                    format!("multipart/mixed; boundary={boundary}"),
                )],
                body: body.into_bytes(),
            }
        }
        ("GET", Some("list")) => {
            let prefix = incoming.q("prefix").unwrap_or_default().to_owned();
            let delimiter = incoming.q("delimiter").is_some();
            let start = format!("{container}/");
            let mut blobs = String::new();
            let mut prefixes = BTreeSet::new();
            for (name, node) in &state.nodes {
                let Some(key) = name.strip_prefix(&start) else {
                    continue;
                };
                let Some(rest) = key.strip_prefix(&prefix) else {
                    continue;
                };
                if delimiter && let Some((first, _)) = rest.split_once('/') {
                    prefixes.insert(format!("{prefix}{first}/"));
                } else if delimiter && hns && node.dir {
                    // A directory is a prefix when listing with a delimiter.
                    prefixes.insert(format!("{key}/"));
                } else {
                    blobs.push_str(&format!(
                        "<Blob><Name>{key}</Name><Properties><Last-Modified>Wed, 01 Jan 2025 00:00:00 GMT</Last-Modified><Etag>0x8DCFAKE</Etag><Content-Length>{}</Content-Length><Content-Type>application/octet-stream</Content-Type><BlobType>BlockBlob</BlobType></Properties></Blob>",
                        node.data.len()
                    ));
                }
            }
            for name in prefixes {
                blobs.push_str(&format!("<BlobPrefix><Name>{name}</Name></BlobPrefix>"));
            }
            xml_page(&format!("<Blobs>{blobs}</Blobs>"), None)
        }
        ("PUT", _) if incoming.h("x-ms-copy-source").is_some() => {
            let source = incoming.h("x-ms-copy-source").unwrap_or_default();
            let path = source
                .split_once("://")
                .and_then(|(_, rest)| rest.split_once('/'))
                .map_or("", |(_, path)| path);
            let path = decode(path.split('?').next().unwrap_or_default());
            let Some(node) = state.nodes.get(&path).cloned() else {
                return error_answer(404, "BlobNotFound");
            };
            if node.dir {
                return error_answer(400, "InvalidUri");
            }
            state.nodes.insert(full, node);
            Answer {
                status: 202,
                headers: vec![("x-ms-copy-status".to_owned(), "success".to_owned())],
                body: Vec::new(),
            }
        }
        ("PUT", _) => {
            if hns && full.ends_with('/') {
                return error_answer(400, "InvalidUri");
            }
            let dir = incoming.h("x-ms-meta-hdi_isfolder") == Some("true");
            state.nodes.insert(
                full,
                Node {
                    dir,
                    data: incoming.body.clone(),
                    pending: Vec::new(),
                },
            );
            answer(201)
        }
        ("HEAD" | "GET", _) => {
            // A hierarchical namespace finds a directory under `key/` too.
            let node = state.nodes.get(&full).or_else(|| {
                hns.then(|| state.nodes.get(full.trim_end_matches('/')))
                    .flatten()
            });
            match node {
                None => error_answer(404, "BlobNotFound"),
                Some(node) => Answer {
                    status: 200,
                    headers: blob_headers(node),
                    body: if incoming.method == "GET" {
                        node.data.clone()
                    } else {
                        Vec::new()
                    },
                },
            }
        }
        ("DELETE", _) => blob_delete(state, &full, hns),
        _ => error_answer(400, "UnsupportedHttpVerb"),
    }
}

fn xml_page(inner: &str, next: Option<usize>) -> Answer {
    let mut reply = answer(200);
    reply.body = format!(
        "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?><EnumerationResults ServiceEndpoint=\"http://x/\">{inner}<NextMarker>{}</NextMarker></EnumerationResults>",
        next.map(|next| next.to_string()).unwrap_or_default()
    )
    .into_bytes();
    reply
        .headers
        .push(("content-type".to_owned(), "application/xml".to_owned()));
    reply
}

/// The headers Azure Files requires of Create File, Create Directory and Set
/// File Properties.
fn missing_file_headers(incoming: &Incoming, preserve: bool) -> bool {
    let wanted = [
        "x-ms-file-attributes",
        "x-ms-file-creation-time",
        "x-ms-file-last-write-time",
    ];
    !wanted.iter().all(|name| incoming.h(name).is_some())
        || (preserve && incoming.h("x-ms-file-attributes") != Some("preserve"))
}

fn files(state: &mut State, incoming: &Incoming) -> Answer {
    let Some(container) = incoming.segments.first().cloned() else {
        let names: Vec<String> = state.containers.iter().cloned().collect();
        let from = incoming
            .q("marker")
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let (names, next) = page(&names, from);
        let mut inner = String::new();
        for name in &names {
            inner.push_str(&format!("<Share><Name>{name}</Name></Share>"));
        }
        return xml_page(&format!("<Shares>{inner}</Shares>"), next);
    };
    let path = incoming.path();
    let full = if path.is_empty() {
        container.clone()
    } else {
        format!("{container}/{path}")
    };
    if incoming.segments.len() == 1 && incoming.q("comp").is_none() {
        return match (incoming.method.as_str(), incoming.q("restype")) {
            ("PUT", Some("share")) => {
                if state.containers.insert(container) {
                    answer(201)
                } else {
                    error_answer(409, "ShareAlreadyExists")
                }
            }
            ("DELETE", Some("share")) => {
                if state.containers.remove(&container) {
                    state
                        .nodes
                        .retain(|name, _| !name.starts_with(&format!("{container}/")));
                    answer(202)
                } else {
                    error_answer(404, "ShareNotFound")
                }
            }
            _ => error_answer(400, "InvalidQueryParameterValue"),
        };
    }
    if !state.containers.contains(&container) {
        return error_answer(404, "ShareNotFound");
    }
    let is_dir_request = incoming.q("restype") == Some("directory");
    let parent_ok = |state: &State| {
        let parts: Vec<&str> = full.split('/').collect();
        parts.len() <= 2
            || state
                .nodes
                .get(&parts[..parts.len() - 1].join("/"))
                .is_some_and(|node| node.dir)
    };
    match (incoming.method.as_str(), incoming.q("comp")) {
        ("GET", Some("list")) => {
            if !path.is_empty() && !state.nodes.get(&full).is_some_and(|node| node.dir) {
                return error_answer(404, "ResourceNotFound");
            }
            let all: Vec<(String, Node)> = children(state, &full)
                .into_iter()
                .map(|(name, node)| (name.clone(), node.clone()))
                .collect();
            let from = incoming
                .q("marker")
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            let (slice, next) = page(&all, from);
            let inner: String = slice
                .iter()
                .map(|(name, node)| {
                    let name = last_name(name);
                    if node.dir {
                        format!("<Directory><Name>{name}</Name><Properties><LastWriteTime>2026-03-10T13:41:25.6073473Z</LastWriteTime></Properties></Directory>")
                    } else {
                        format!("<File><Name>{name}</Name><Properties><Content-Length>{}</Content-Length><LastWriteTime>2026-03-10T13:41:25.6073473Z</LastWriteTime><Etag>\"0x8D\"</Etag></Properties></File>", node.data.len())
                    }
                })
                .collect();
            xml_page(&format!("<Entries>{inner}</Entries>"), next)
        }
        ("HEAD", None) => match state.nodes.get(&full) {
            None => error_answer(404, "ResourceNotFound"),
            Some(node) if node.dir && !is_dir_request => error_answer(409, "ResourceTypeMismatch"),
            Some(node) if !node.dir && is_dir_request => error_answer(409, "ResourceTypeMismatch"),
            Some(node) => {
                let mut reply = answer(200);
                reply.headers = vec![
                    ("content-length".to_owned(), node.data.len().to_string()),
                    (
                        "last-modified".to_owned(),
                        "Fri, 26 Jun 2015 23:39:12 GMT".to_owned(),
                    ),
                    (
                        "x-ms-file-last-write-time".to_owned(),
                        "2026-03-10T13:41:25.6073473Z".to_owned(),
                    ),
                    ("etag".to_owned(), "\"0x3\"".to_owned()),
                ];
                reply
            }
        },
        ("PUT", None) if is_dir_request => {
            if missing_file_headers(incoming, false) {
                return error_answer(400, "MissingRequiredHeader");
            }
            if !parent_ok(state) {
                return error_answer(404, "ParentNotFound");
            }
            if state.nodes.contains_key(&full) {
                return error_answer(409, "ResourceAlreadyExists");
            }
            state.nodes.insert(
                full,
                Node {
                    dir: true,
                    ..Node::default()
                },
            );
            answer(201)
        }
        ("PUT", None) => {
            if missing_file_headers(incoming, false)
                || incoming.h("x-ms-content-length").is_none()
                || incoming.h("x-ms-type") != Some("file")
            {
                return error_answer(400, "MissingRequiredHeader");
            }
            if !parent_ok(state) {
                return error_answer(404, "ParentNotFound");
            }
            if state.nodes.get(&full).is_some_and(|node| node.dir) {
                return error_answer(409, "ResourceTypeMismatch");
            }
            let size: usize = incoming
                .h("x-ms-content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            state.nodes.insert(
                full,
                Node {
                    data: vec![0; size],
                    ..Node::default()
                },
            );
            answer(201)
        }
        ("PUT", Some("properties")) => {
            if missing_file_headers(incoming, true) {
                return error_answer(400, "MissingRequiredHeader");
            }
            let size: usize = incoming
                .h("x-ms-content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            match state.nodes.get_mut(&full) {
                Some(node) if !node.dir => {
                    node.data.resize(size, 0);
                    answer(200)
                }
                _ => error_answer(404, "ResourceNotFound"),
            }
        }
        ("PUT", Some("range")) => {
            let Some(node) = state.nodes.get_mut(&full) else {
                return error_answer(404, "ResourceNotFound");
            };
            let spec = incoming
                .h("x-ms-range")
                .and_then(|s| s.strip_prefix("bytes="));
            let Some((start, end)) = spec
                .and_then(|s| s.split_once('-'))
                .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
            else {
                return error_answer(400, "InvalidHeaderValue");
            };
            if end + 1 - start != incoming.body.len() || incoming.body.len() > 4 * 1024 * 1024 {
                return error_answer(400, "InvalidHeaderValue");
            }
            if end >= node.data.len() {
                return error_answer(416, "InvalidRange");
            }
            node.data[start..=end].copy_from_slice(&incoming.body);
            answer(201)
        }
        ("PUT", Some("rename")) => {
            // The source is the full URL of the file (the real service
            // refuses a bare path).
            let source = incoming.h("x-ms-file-rename-source").unwrap_or_default();
            let source = source
                .split_once("://")
                .and_then(|(_, rest)| rest.split_once('/'))
                .map_or("", |(_, path)| path);
            let source = decode(source).trim_start_matches('/').to_owned();
            if !state.nodes.contains_key(&source) {
                return error_answer(404, "ResourceNotFound");
            }
            if state.nodes.contains_key(&full) {
                return error_answer(409, "ResourceAlreadyExists");
            }
            if !parent_ok(state) {
                return error_answer(404, "ParentNotFound");
            }
            let moved: Vec<(String, Node)> = state
                .nodes
                .iter()
                .filter(|(name, _)| **name == source || name.starts_with(&format!("{source}/")))
                .map(|(name, node)| (name.clone(), node.clone()))
                .collect();
            for (name, node) in moved {
                state.nodes.remove(&name);
                state
                    .nodes
                    .insert(format!("{full}{}", &name[source.len()..]), node);
            }
            answer(200)
        }
        ("GET", None) => match state.nodes.get(&full) {
            None => error_answer(404, "ResourceNotFound"),
            Some(node) if node.dir => error_answer(409, "ResourceTypeMismatch"),
            Some(node) => {
                let mut reply = answer(206);
                if let Some((start, end)) = range_of(incoming, "x-ms-range", node.data.len()) {
                    reply.body = node.data[start..=end].to_vec();
                } else {
                    reply.status = 200;
                    reply.body = node.data.clone();
                }
                reply
            }
        },
        ("DELETE", None) => {
            let Some(node) = state.nodes.get(&full) else {
                return error_answer(404, "ResourceNotFound");
            };
            if node.dir != is_dir_request {
                return error_answer(409, "ResourceTypeMismatch");
            }
            if node.dir && !children(state, &full).is_empty() {
                return error_answer(409, "DirectoryNotEmpty");
            }
            state.nodes.remove(&full);
            answer(202)
        }
        _ => error_answer(400, "UnsupportedHttpVerb"),
    }
}
