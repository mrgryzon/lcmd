//! Azure Storage Shared Key authorization (Blob, Queue and File services,
//! version 2015-02-21 and later):
//! <https://learn.microsoft.com/en-us/rest/api/storageservices/authorize-with-shared-key>.

use std::collections::BTreeMap;
use std::time::SystemTime;

use base64::Engine as _;
use ring::hmac;

use super::{Request, time};

/// The standard headers of the string to sign, in order.
const STANDARD_HEADERS: [&str; 11] = [
    "content-encoding",
    "content-language",
    "content-length",
    "content-md5",
    "content-type",
    "date",
    "if-modified-since",
    "if-match",
    "if-none-match",
    "if-unmodified-since",
    "range",
];

fn fold_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The string to sign of `request` for the storage account `account`.
pub(crate) fn string_to_sign(request: &Request, account: &str) -> String {
    let mut text = String::new();
    text.push_str(request.method.as_str());
    text.push('\n');
    for name in STANDARD_HEADERS {
        let value = if name == "content-length" {
            // Empty when zero (since 2015-02-21).
            match request.header_value(name) {
                Some(length) => length.to_owned(),
                None if request.body.is_empty() => String::new(),
                None => request.body.len().to_string(),
            }
            .trim()
            .trim_start_matches('0')
            .to_owned()
        } else {
            request.header_value(name).unwrap_or_default().to_owned()
        };
        text.push_str(&value);
        text.push('\n');
    }
    let mut headers: Vec<(String, String)> = request
        .headers
        .iter()
        .filter(|(name, _)| name.starts_with("x-ms-"))
        .map(|(name, value)| (name.to_ascii_lowercase(), fold_whitespace(value)))
        .collect();
    headers.sort();
    for (name, value) in headers {
        text.push_str(&name);
        text.push(':');
        text.push_str(&value);
        text.push('\n');
    }
    text.push('/');
    text.push_str(account);
    text.push_str(&request.encoded_path());
    let mut parameters: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (name, value) in &request.query {
        parameters
            .entry(name.to_ascii_lowercase())
            .or_default()
            .push(value);
    }
    for (name, mut values) in parameters {
        values.sort_unstable();
        text.push('\n');
        text.push_str(&name);
        text.push(':');
        text.push_str(&values.join(","));
    }
    text
}

/// The base64 signature of `string_to_sign` with the decoded account key.
pub(crate) fn signature(key: &[u8], string_to_sign: &str) -> String {
    let tag = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key),
        string_to_sign.as_bytes(),
    );
    base64::engine::general_purpose::STANDARD.encode(tag.as_ref())
}

/// Adds `x-ms-date` and `Authorization` to `request`.
pub(crate) fn sign(request: &mut Request, account: &str, key: &[u8], now: SystemTime) {
    request.set_header("x-ms-date", &time::http_date(now));
    let signature = signature(key, &string_to_sign(request, account));
    request.set_header("authorization", &format!("SharedKey {account}:{signature}"));
}

#[cfg(test)]
mod tests {
    use reqwest::Method;

    use super::super::Endpoint;
    use super::*;

    /// The "Version 2015-02-21 and later" Create Container example of the
    /// Shared Key documentation.
    #[test]
    fn documented_create_container_string_to_sign() {
        let endpoint = Endpoint::parse("http://myaccount").unwrap();
        let mut request = Request::new(Method::PUT, &endpoint)
            .segment("mycontainer")
            .query("restype", "container")
            .query("timeout", "30")
            .header("x-ms-version", "2015-02-21")
            .header("content-length", "0");
        request.set_header("x-ms-date", "Fri, 26 Jun 2015 23:39:12 GMT");
        let expected = "PUT\n\n\n\n\n\n\n\n\n\n\n\nx-ms-date:Fri, 26 Jun 2015 23:39:12 GMT\nx-ms-version:2015-02-21\n/myaccount/mycontainer\nrestype:container\ntimeout:30";
        assert_eq!(string_to_sign(&request, "myaccount"), expected);
        // Checked against `openssl dgst -sha256 -mac HMAC` with the same key.
        assert_eq!(
            signature(b"lcmd-test-key-not-a-secret", expected),
            "8RkmuN6EHIzf06196rOeB3dZwlwkU3GJQlP1No97T+0="
        );
        // `sign` puts the same date and signature in.
        let mut signed = request.clone();
        sign(
            &mut signed,
            "myaccount",
            b"lcmd-test-key-not-a-secret",
            time::at(1_435_361_952),
        );
        assert_eq!(
            signed.header_value("authorization"),
            Some("SharedKey myaccount:8RkmuN6EHIzf06196rOeB3dZwlwkU3GJQlP1No97T+0=")
        );
    }

    /// The canonicalized resource examples of the documentation (List Blobs
    /// with a repeated parameter; Get Container Metadata), and an emulator
    /// endpoint with the account in the path.
    #[test]
    fn documented_canonicalized_resources() {
        let endpoint = Endpoint::parse("http://myaccount.blob.core.windows.net").unwrap();
        let list = Request::new(Method::GET, &endpoint)
            .segment("mycontainer")
            .query("restype", "container")
            .query("comp", "list")
            .query("include", "snapshots")
            .query("include", "metadata")
            .query("include", "uncommittedblobs");
        assert!(
            string_to_sign(&list, "myaccount").ends_with(
                "\n/myaccount/mycontainer\ncomp:list\ninclude:metadata,snapshots,uncommittedblobs\nrestype:container"
            ),
            "{}",
            string_to_sign(&list, "myaccount")
        );
        let emulator = Endpoint::parse("http://127.0.0.1:10000/devstoreaccount1").unwrap();
        let blob = Request::new(Method::PUT, &emulator)
            .segment("data")
            .key("a b/")
            .header("Content-Type", "text/plain")
            .header("x-ms-blob-type", "BlockBlob")
            .body(&b"hello"[..]);
        let text = string_to_sign(&blob, "devstoreaccount1");
        assert_eq!(
            text,
            "PUT\n\n\n5\n\ntext/plain\n\n\n\n\n\n\nx-ms-blob-type:BlockBlob\n/devstoreaccount1/devstoreaccount1/data/a%20b/"
        );
    }

    /// The File service and Data Lake use the same string to sign as Blob
    /// (the documentation's "Blob, Queue, and File Services" format); these
    /// are requests of the Azure Files backend with the string built by hand
    /// from that format and its HMAC checked against `openssl dgst -sha256
    /// -mac HMAC` with the same key.
    #[test]
    fn file_service_requests_use_the_blob_format() {
        const KEY: &[u8] = b"lcmd-test-key-not-a-secret";
        let endpoint = Endpoint::parse("https://myaccount.file.core.windows.net").unwrap();
        let date = "Fri, 26 Jun 2015 23:39:12 GMT";
        let version = "2023-11-03";

        let put_range = Request::new(Method::PUT, &endpoint)
            .segment("myshare")
            .key("dir/my file.txt")
            .query("comp", "range")
            .header("x-ms-version", version)
            .header("x-ms-range", "bytes=0-4")
            .header("x-ms-write", "update")
            .body(&b"hello"[..]);
        let mut put_range = put_range;
        put_range.set_header("x-ms-date", date);
        let text = string_to_sign(&put_range, "myaccount");
        assert_eq!(
            text,
            "PUT\n\n\n5\n\n\n\n\n\n\n\n\nx-ms-date:Fri, 26 Jun 2015 23:39:12 GMT\nx-ms-range:bytes=0-4\nx-ms-version:2023-11-03\nx-ms-write:update\n/myaccount/myshare/dir/my%20file.txt\ncomp:range"
        );
        assert_eq!(
            signature(KEY, &text),
            "pN3AiuWz23V7RIH1v4cukmfgQuvHDCeWpAg5DGXEx6s="
        );

        let mut rename = Request::new(Method::PUT, &endpoint)
            .segment("myshare")
            .key("new/a.txt")
            .query("comp", "rename")
            .header("x-ms-version", version)
            .header("x-ms-file-rename-source", "/myshare/old%20dir/a.txt")
            .header("content-length", "0");
        rename.set_header("x-ms-date", date);
        let text = string_to_sign(&rename, "myaccount");
        assert_eq!(
            text,
            "PUT\n\n\n\n\n\n\n\n\n\n\n\nx-ms-date:Fri, 26 Jun 2015 23:39:12 GMT\nx-ms-file-rename-source:/myshare/old%20dir/a.txt\nx-ms-version:2023-11-03\n/myaccount/myshare/new/a.txt\ncomp:rename"
        );
        assert_eq!(
            signature(KEY, &text),
            "79iq0Ekw044YwO1C2c5i1pmpP0CKs2at1YmxzkqMtSw="
        );

        let mut list = Request::new(Method::GET, &endpoint)
            .segment("myshare")
            .key("dir")
            .query("restype", "directory")
            .query("comp", "list")
            .query("include", "Timestamps,ETag")
            .query("maxresults", "5000")
            .header("x-ms-version", version)
            .header("x-ms-file-extended-info", "true");
        list.set_header("x-ms-date", date);
        let text = string_to_sign(&list, "myaccount");
        assert_eq!(
            text,
            "GET\n\n\n\n\n\n\n\n\n\n\n\nx-ms-date:Fri, 26 Jun 2015 23:39:12 GMT\nx-ms-file-extended-info:true\nx-ms-version:2023-11-03\n/myaccount/myshare/dir\ncomp:list\ninclude:Timestamps,ETag\nmaxresults:5000\nrestype:directory"
        );
        assert_eq!(
            signature(KEY, &text),
            "Sm+oxLH0IsnDYuk4zkijDGAny8sYn0/Zg3/4oFv4iRk="
        );

        // Data Lake: PATCH with an empty body (Content-Length 0 is not signed).
        let dfs = Endpoint::parse("https://myaccount.dfs.core.windows.net").unwrap();
        let mut flush = Request::new(Method::PATCH, &dfs)
            .segment("fs")
            .key("a/b")
            .query("action", "flush")
            .query("position", "5")
            .query("close", "true")
            .header("x-ms-version", version)
            .header("content-length", "0");
        flush.set_header("x-ms-date", date);
        assert_eq!(
            string_to_sign(&flush, "myaccount"),
            "PATCH\n\n\n\n\n\n\n\n\n\n\n\nx-ms-date:Fri, 26 Jun 2015 23:39:12 GMT\nx-ms-version:2023-11-03\n/myaccount/fs/a/b\naction:flush\nclose:true\nposition:5"
        );
    }
}
