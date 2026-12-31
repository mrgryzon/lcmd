//! `object_store` and REST layer errors as [`VfsError`]s with sentences a user
//! can act on.
//!
//! Messages never contain a secret: request URLs lose their query strings
//! (shared access signatures and presigned parameters live there) and nothing
//! else of a request is quoted.

use std::io;

use lcmd_core::VfsError;
use lcmd_core::i18n::{Fill, gettext};
use lcmd_core::network::{CloudProvider, CloudUri};

use crate::rest::RestError;

/// What the failed request was about, for a precise message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Subject {
    /// An object or folder.
    Entry,
    /// The bucket or container itself (listing its root).
    Root,
}

/// An error sentence with the technical details behind it, carried as the
/// source of the [`io::Error`] inside a [`VfsError::Io`] (see [`detail_of`]).
/// `Display` shows the sentence only.
#[derive(Debug)]
struct Detailed {
    summary: String,
    detail: String,
}

impl std::fmt::Display for Detailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.summary)
    }
}

impl std::error::Error for Detailed {}

/// The technical details of a cloud storage error (HTTP status, the service's
/// error code and message, the reason of a connection failure), several lines
/// of English text without secrets, when the error carries them.
pub fn detail_of(error: &VfsError) -> Option<&str> {
    let VfsError::Io { source, .. } = error else {
        return None;
    };
    source
        .get_ref()?
        .downcast_ref::<Detailed>()
        .map(|detailed| detailed.detail.as_str())
}

/// `error` with `detail` attached (only an I/O error can carry it).
fn with_detail(error: VfsError, detail: &str) -> VfsError {
    match error {
        VfsError::Io { location, source } => {
            let kind = source.kind();
            let summary = source.to_string();
            VfsError::Io {
                location,
                source: io::Error::new(
                    kind,
                    Detailed {
                        summary,
                        detail: cap(detail.trim()),
                    },
                ),
            }
        }
        other => other,
    }
}

/// At most 2000 characters.
fn cap(text: &str) -> String {
    match text.char_indices().nth(2000) {
        Some((index, _)) => format!("{}…", &text[..index]),
        None => text.to_owned(),
    }
}

/// Maps an `object_store` error of a request on `uri` to a [`VfsError`].
pub(crate) fn map(uri: &CloudUri, subject: Subject, error: object_store::Error) -> VfsError {
    let detail = object_store_detail(uri, &error);
    with_detail(map_summary(uri, subject, error), &detail)
}

/// The details of an `object_store` error: what was addressed, the status and
/// service code and message when the text has them, and the full chain.
fn object_store_detail(uri: &CloudUri, error: &object_store::Error) -> String {
    let chain = chain_text(error);
    let mut lines = vec![format!("Location: {}", uri.to_uri())];
    if let Some(status) = status_in(&chain) {
        lines.push(format!("HTTP status: {status}"));
    }
    if let Some(code) = xml_value(&chain, "Code") {
        lines.push(format!("Error code: {code}"));
    }
    if let Some(message) = xml_value(&chain, "Message") {
        lines.push(format!("Message: {message}"));
    }
    lines.push(format!("Error: {chain}"));
    lines.join("\n")
}

/// The HTTP status after "status code: " or "returned ", when the text has one.
fn status_in(text: &str) -> Option<u16> {
    ["status code: ", "returned ", "HTTP "]
        .iter()
        .find_map(|marker| {
            let rest = &text[text.find(marker)? + marker.len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits
                .parse::<u16>()
                .ok()
                .filter(|status| (100..600).contains(status))
        })
}

/// The text of the first `<tag>…</tag>` in `text`.
fn xml_value(text: &str, tag: &str) -> Option<String> {
    let start = text.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + text[start..].find(&format!("</{tag}>"))?;
    let value = text[start..end].trim();
    (!value.is_empty() && value.len() <= 300).then(|| value.to_owned())
}

fn map_summary(uri: &CloudUri, subject: Subject, error: object_store::Error) -> VfsError {
    let location = uri.to_uri();
    // The service's own code says more than the status behind these variants
    // (403 is a wrong signature as well as a missing permission).
    if matches!(
        error,
        object_store::Error::NotFound { .. }
            | object_store::Error::PermissionDenied { .. }
            | object_store::Error::Unauthenticated { .. }
    ) && let Some(mapped) =
        xml_value(&chain_text(&error), "Code").and_then(|code| map_rest_code(uri, subject, &code))
    {
        return mapped;
    }
    match error {
        object_store::Error::NotFound { .. } if subject == Subject::Root => {
            io_error(&location, io::ErrorKind::NotFound, missing_container(uri))
        }
        object_store::Error::NotFound { .. } => VfsError::NotFound(location),
        object_store::Error::AlreadyExists { .. } => VfsError::already_exists(&location),
        object_store::Error::Unauthenticated { .. } => {
            io_error(&location, io::ErrorKind::PermissionDenied, refused_secret())
        }
        object_store::Error::PermissionDenied { .. } => io_error(
            &location,
            io::ErrorKind::PermissionDenied,
            gettext("Access denied: the credentials do not allow this operation."),
        ),
        object_store::Error::NotSupported { .. } | object_store::Error::NotImplemented { .. } => {
            VfsError::Unsupported
        }
        object_store::Error::InvalidPath { source } => io_error(
            &location,
            io::ErrorKind::InvalidInput,
            // Translators: {reason} is a technical explanation in English.
            gettext("The object key cannot be used: {reason}")
                .fill(&[("reason", &redact(&source.to_string()))]),
        ),
        other => generic(&location, uri, &other),
    }
}

/// Maps an error of the REST layer (account level, folder markers) of a
/// request on `uri` to a [`VfsError`].
pub(crate) fn map_rest(uri: &CloudUri, subject: Subject, error: &RestError) -> VfsError {
    with_detail(
        map_rest_summary(uri, subject, error),
        &rest_detail(uri, error),
    )
}

/// The details of a REST layer error: one line per known part.
fn rest_detail(uri: &CloudUri, error: &RestError) -> String {
    let mut lines = vec![format!("Location: {}", uri.to_uri())];
    match error {
        RestError::Status {
            status,
            code,
            message,
        } => {
            lines.push(format!("HTTP status: {status}"));
            if let Some(code) = code {
                lines.push(format!("Error code: {code}"));
            }
            if let Some(message) = message {
                lines.push(format!("Message: {message}"));
            }
        }
        RestError::Timeout => lines.push("Error: the request timed out".to_owned()),
        RestError::Connect(detail) => lines.push(format!("Connection: {}", redact(detail))),
        RestError::TooLarge | RestError::Invalid(_) | RestError::Config(_) => {
            lines.push(format!("Error: {}", redact(&error.to_string())));
        }
    }
    lines.join("\n")
}

fn map_rest_summary(uri: &CloudUri, subject: Subject, error: &RestError) -> VfsError {
    let location = uri.to_uri();
    if let Some(mapped) = error
        .code()
        .and_then(|code| map_rest_code(uri, subject, code))
    {
        return mapped;
    }
    match error {
        RestError::Status { status: 401, .. } => auth_failed(&location),
        RestError::Status { status: 403, .. } => denied(&location),
        RestError::Status { status: 404, .. } if subject == Subject::Root => {
            io_error(&location, io::ErrorKind::NotFound, missing_container(uri))
        }
        RestError::Status { status: 404, .. } => VfsError::NotFound(location),
        RestError::Status { status: 409, .. } => VfsError::already_exists(&location),
        RestError::Status { status: 301, .. } => other_region(&location),
        RestError::Timeout => io_error(
            &location,
            io::ErrorKind::TimedOut,
            gettext("The server did not answer in time."),
        ),
        RestError::Connect(detail) => io_error(
            &location,
            io::ErrorKind::ConnectionRefused,
            could_not_connect(uri, &short(&redact(detail))),
        ),
        RestError::Config(detail) => io_error(
            &location,
            io::ErrorKind::InvalidInput,
            // Translators: {detail} is a technical explanation in English.
            gettext("The location cannot be used: {detail}")
                .fill(&[("detail", &short(&redact(detail)))]),
        ),
        other => io_error(
            &location,
            io::ErrorKind::Other,
            reported(&short(&redact(&other.to_string()))),
        ),
    }
}

/// The message of a request that the service refused because of the access
/// key or secret, so that a new login question can say so.
#[must_use]
pub fn refused_secret() -> String {
    gettext(
        "Authentication failed: the access key or secret was rejected. Check the credentials of the location.",
    )
}

fn auth_failed(location: &str) -> VfsError {
    io_error(location, io::ErrorKind::PermissionDenied, refused_secret())
}

fn denied(location: &str) -> VfsError {
    io_error(
        location,
        io::ErrorKind::PermissionDenied,
        gettext("Access denied: the credentials do not allow this operation."),
    )
}

fn other_region(location: &str) -> VfsError {
    io_error(
        location,
        io::ErrorKind::Other,
        gettext("The bucket is in another region: set the region of the location."),
    )
}

/// The error of a service error code, for the codes with a better sentence
/// than their status.
fn map_rest_code(uri: &CloudUri, subject: Subject, code: &str) -> Option<VfsError> {
    let location = uri.to_uri();
    Some(match code {
        "NoSuchBucket" | "ContainerNotFound" | "FilesystemNotFound" | "ShareNotFound" => {
            io_error(&location, io::ErrorKind::NotFound, missing_container(uri))
        }
        "PathNotFound" | "ResourceNotFound" | "ParentNotFound" | "SourcePathNotFound" => {
            VfsError::NotFound(location)
        }
        "BucketAlreadyOwnedByYou"
        | "ContainerAlreadyExists"
        | "FilesystemAlreadyExists"
        | "ShareAlreadyExists"
        | "PathAlreadyExists"
        | "ResourceAlreadyExists" => VfsError::already_exists(&location),
        "DirectoryNotEmpty" => io_error(
            &location,
            io::ErrorKind::DirectoryNotEmpty,
            gettext("The folder is not empty."),
        ),
        "ShareBeingDeleted" | "FilesystemBeingDeleted" => io_error(
            &location,
            io::ErrorKind::ResourceBusy,
            gettext(
                "A share or file system of this name is still being deleted. Try again in a minute.",
            ),
        ),
        "SharingViolation" | "ShareHasSnapshots" | "LeaseIdMissing" | "LeaseIsAlreadyPresent" => {
            io_error(
                &location,
                io::ErrorKind::ResourceBusy,
                gettext("The file or folder is in use or locked."),
            )
        }
        "ResourceTypeMismatch" => io_error(
            &location,
            io::ErrorKind::InvalidInput,
            gettext("A file was used as a folder or a folder as a file."),
        ),
        "BucketAlreadyExists" => io_error(
            &location,
            io::ErrorKind::AlreadyExists,
            gettext(
                "Another account already uses this bucket name. Bucket names are shared by everyone: choose another one.",
            ),
        ),
        "BucketNotEmpty" => io_error(
            &location,
            io::ErrorKind::DirectoryNotEmpty,
            gettext("The bucket is not empty."),
        ),
        "ContainerBeingDeleted" => io_error(
            &location,
            io::ErrorKind::ResourceBusy,
            gettext("A container of this name is still being deleted. Try again in a minute."),
        ),
        "InvalidBucketName" => io_error(
            &location,
            io::ErrorKind::InvalidInput,
            lcmd_core::network::UriProblem::InvalidNewBucket.translated(),
        ),
        "InvalidResourceName" | "OutOfRangeInput" if subject == Subject::Root => io_error(
            &location,
            io::ErrorKind::InvalidInput,
            lcmd_core::network::UriProblem::InvalidNewContainer.translated(),
        ),
        "TooManyBuckets" => io_error(
            &location,
            io::ErrorKind::QuotaExceeded,
            gettext("The account cannot have more buckets."),
        ),
        "InvalidAccessKeyId"
        | "SignatureDoesNotMatch"
        | "AuthenticationFailed"
        | "InvalidAuthenticationInfo"
        | "NoAuthenticationInformation" => auth_failed(&location),
        "AccessDenied"
        | "AuthorizationFailure"
        | "AuthorizationPermissionMismatch"
        | "AuthorizationResourceTypeMismatch"
        | "AuthorizationServiceMismatch"
        | "PublicAccessNotPermitted"
        | "AllAccessDisabled" => denied(&location),
        "PermanentRedirect"
        | "AuthorizationHeaderMalformed"
        | "IllegalLocationConstraintException" => other_region(&location),
        _ => return None,
    })
}

pub(crate) fn missing_container(uri: &CloudUri) -> String {
    match uri.provider {
        // Translators: {name} is the name of an S3 bucket.
        CloudProvider::S3 => {
            gettext("The bucket “{name}” does not exist.").fill(&[("name", &uri.container)])
        }
        // Translators: {name} is an Azure Blob container, {account} its storage account.
        CloudProvider::Azure => {
            gettext("The container “{name}” does not exist in the storage account “{account}”.")
                .fill(&[("name", &uri.container), ("account", &uri.account)])
        }
        // Translators: {name} is an Azure Data Lake file system, {account} its storage account.
        CloudProvider::AzureDfs => {
            gettext("The file system “{name}” does not exist in the storage account “{account}”.")
                .fill(&[("name", &uri.container), ("account", &uri.account)])
        }
        // Translators: {name} is an Azure Files share, {account} its storage account.
        CloudProvider::AzureFiles => {
            gettext("The share “{name}” does not exist in the storage account “{account}”.")
                .fill(&[("name", &uri.container), ("account", &uri.account)])
        }
    }
}

/// "Could not connect", saying so when the host name does not resolve (for an
/// Azure account with the hint that the account name may be wrong).
/// The plain words first, the technical `detail` of the failure below them.
fn could_not_connect(uri: &CloudUri, detail: &str) -> String {
    let lower = detail.to_ascii_lowercase();
    let no_such_host = lower.contains("dns error")
        || lower.contains("failed to lookup address")
        || lower.contains("name or service not known")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("no such host");
    if uri.provider.has_account() && no_such_host {
        let plain = gettext(
            "Could not connect to the server. No server was found for this storage account name: check that it is spelled correctly, and that there is a network connection.",
        );
        format!("{plain}\n{detail}")
    } else if no_such_host {
        let plain = gettext("Could not connect to the server.");
        format!(
            "{plain}\n{}\n{detail}",
            lcmd_core::network::name_lookup_failed()
        )
    } else {
        format!("{}\n{detail}", gettext("Could not connect to the server."))
    }
}

/// An error lcmd has no words for: that the service failed, and what it said
/// below.
fn reported(detail: &str) -> String {
    format!(
        "{}\n{detail}",
        gettext("The cloud storage reported an error.")
    )
}

fn generic(location: &str, uri: &CloudUri, error: &object_store::Error) -> VfsError {
    let chain = chain_text(error);
    // An error after retries names the limit of the retries ("retry_timeout:
    // 60s"), which does not say that the time ran out.
    let lower = chain.to_ascii_lowercase().replace("retry_timeout", "");
    let (kind, message) = if lower.contains("timed out") || lower.contains("timeout") {
        (
            io::ErrorKind::TimedOut,
            gettext("The server did not answer in time."),
        )
    } else if lower.contains("permanentredirect")
        || lower.contains("authorizationheadermalformed")
        || lower.contains("301 moved permanently")
    {
        (
            io::ErrorKind::Other,
            gettext("The bucket is in another region: set the region of the location."),
        )
    } else if lower.contains("nosuchbucket") || lower.contains("containernotfound") {
        (io::ErrorKind::NotFound, missing_container(uri))
    } else if lower.contains("invalidaccesskeyid")
        || lower.contains("signaturedoesnotmatch")
        || lower.contains("authenticationfailed")
        || lower.contains("403 forbidden") && lower.contains("signature")
    {
        (io::ErrorKind::PermissionDenied, refused_secret())
    } else if lower.contains("accessdenied")
        || lower.contains("authorizationfailure")
        || lower.contains("publicaccessnotpermitted")
        || lower.contains("403 forbidden")
    {
        (
            io::ErrorKind::PermissionDenied,
            gettext("Access denied: the credentials do not allow this operation."),
        )
    } else if lower.contains("dns")
        || lower.contains("connect")
        || lower.contains("error sending request")
        || lower.contains("connection")
    {
        (
            io::ErrorKind::ConnectionRefused,
            could_not_connect(uri, &short(&chain)),
        )
    } else {
        (io::ErrorKind::Other, reported(&short(&chain)))
    };
    io_error(location, kind, message)
}

pub(crate) fn io_error(location: &str, kind: io::ErrorKind, message: String) -> VfsError {
    VfsError::Io {
        location: location.to_owned(),
        source: io::Error::new(kind, message),
    }
}

/// The error and its sources, redacted.
fn chain_text(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        let part = inner.to_string();
        if !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        source = inner.source();
    }
    redact(&text)
}

/// The first line, at most 300 characters.
fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    match line.char_indices().nth(300) {
        Some((index, _)) => format!("{}…", &line[..index]),
        None => line.to_owned(),
    }
}

/// Removes query strings from the URLs in `text`: shared access signatures and
/// presigned request parameters are secrets. The access key ID that services
/// echo back is hidden too.
pub(crate) fn redact(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_url(rest) {
        output.push_str(&rest[..start]);
        let url = &rest[start..];
        let end = url
            .find(|character: char| {
                character.is_whitespace() || matches!(character, ')' | '"' | '\'' | '>')
            })
            .unwrap_or(url.len());
        let (url, after) = url.split_at(end);
        match url.find('?') {
            Some(query) => {
                output.push_str(&url[..query]);
                output.push_str("?…");
            }
            None => output.push_str(url),
        }
        rest = after;
    }
    output.push_str(rest);
    let mut output = redact_blocks(output);
    // Signatures can also show up outside a URL (headers, XML bodies).
    for marker in [
        "sig=",
        "Signature=",
        "X-Amz-Credential=",
        "X-Amz-Security-Token=",
        // The access key ID (also the first part of a credential scope).
        "AWSAccessKeyId=",
        "Credential=",
    ] {
        let mut from = 0;
        while let Some(found) = output[from..].find(marker) {
            let value = from + found + marker.len();
            let end = output[value..]
                .find(|character: char| {
                    matches!(character, '&' | ',')
                        || character.is_whitespace()
                        || matches!(character, '<' | '"' | ')' | '\'')
                })
                .map_or(output.len(), |offset| value + offset);
            output.replace_range(value..end, "…");
            from = value + "…".len();
        }
    }
    output
}

/// Blanks what the services echo back about a signed request: the
/// `Authorization` header and the XML elements that repeat the string that was
/// signed (`SignatureDoesNotMatch` answers).
fn redact_blocks(mut text: String) -> String {
    for tag in [
        "StringToSign",
        "StringToSignBytes",
        "SignatureProvided",
        "CanonicalRequest",
        "CanonicalRequestBytes",
        "AuthorizationHeader",
        "AWSAccessKeyId",
    ] {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        let mut from = 0;
        while let Some(found) = text[from..].find(&open) {
            let start = from + found + open.len();
            let end = text[start..]
                .find(&close)
                .map_or(text.len(), |at| start + at);
            text.replace_range(start..end, "…");
            from = start + "…".len();
        }
    }
    // ASCII lowercasing keeps byte offsets.
    let mut from = 0;
    while let Some(found) = text.to_ascii_lowercase()[from..].find("authorization:") {
        let start = from + found + "authorization:".len();
        let end = text[start..]
            .find(['\n', '\r'])
            .map_or(text.len(), |at| start + at);
        text.replace_range(start..end, " …");
        from = start + " …".len();
    }
    text
}

fn find_url(text: &str) -> Option<usize> {
    match (text.find("https://"), text.find("http://")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The message of a [`VfsError`] as an [`io::Error`] for readers and writers.
pub(crate) fn into_io(error: VfsError) -> io::Error {
    match error {
        VfsError::Io { source, .. } => source,
        VfsError::NotFound(location) => io::Error::new(io::ErrorKind::NotFound, location),
        VfsError::Cancelled => io::Error::new(
            io::ErrorKind::Interrupted,
            lcmd_core::i18n::gettext("operation cancelled"),
        ),
        other => io::Error::other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uri() -> CloudUri {
        CloudUri::parse("s3://bucket/a/b").unwrap()
    }

    fn boxed(text: &str) -> Box<dyn std::error::Error + Send + Sync> {
        text.into()
    }

    #[test]
    fn a_name_that_cannot_be_looked_up_is_said() {
        let detail = "dns error: failed to lookup address information: \
                      Temporary failure in name resolution";
        let s3 = could_not_connect(&uri(), detail);
        let plain = "Could not connect to the server.";
        assert_eq!(
            s3,
            format!(
                "{plain}\n{}\n{detail}",
                lcmd_core::network::name_lookup_failed()
            )
        );
        let azure = CloudUri::parse("azure://account/container/").unwrap();
        let azure = could_not_connect(&azure, detail);
        assert!(azure.starts_with(plain), "{azure}");
        assert!(
            azure.ends_with(&format!("that there is a network connection.\n{detail}")),
            "{azure}"
        );
        let refused = could_not_connect(&uri(), "Connection refused");
        assert_eq!(refused, format!("{plain}\nConnection refused"));
        assert_eq!(reported("odd"), "The cloud storage reported an error.\nodd");
    }

    #[test]
    fn the_limit_of_the_retries_is_not_a_timeout() {
        let error = object_store::Error::Generic {
            store: "S3",
            source: boxed(
                "Error performing GET https://bucket.example/ in 337ms, after 3 retries, \
                 max_retries: 3, retry_timeout: 60s - HTTP error: error sending request: \
                 dns error: failed to lookup address information: \
                 Temporary failure in name resolution",
            ),
        };
        let text = map(&uri(), Subject::Entry, error).to_string();
        let said = format!(
            "Could not connect to the server.\n{}\n",
            lcmd_core::network::name_lookup_failed()
        );
        assert!(text.contains(&said), "{text}");
    }

    #[test]
    fn errors_map_to_clear_messages() {
        let not_found = map(
            &uri(),
            Subject::Entry,
            object_store::Error::NotFound {
                path: "a/b".to_owned(),
                source: boxed("404"),
            },
        );
        assert!(
            matches!(not_found, VfsError::NotFound(ref location) if location == "s3://bucket/a/b")
        );
        let root = map(
            &CloudUri::parse("s3://bucket/").unwrap(),
            Subject::Root,
            object_store::Error::NotFound {
                path: String::new(),
                source: boxed("404"),
            },
        );
        assert!(
            root.to_string()
                .contains("The bucket “bucket” does not exist."),
            "{root}"
        );
        let auth = map(
            &uri(),
            Subject::Entry,
            object_store::Error::Unauthenticated {
                path: "a/b".to_owned(),
                source: boxed("401"),
            },
        );
        assert!(auth.to_string().contains("Authentication failed"), "{auth}");
        let denied = map(
            &uri(),
            Subject::Entry,
            object_store::Error::Generic {
                store: "S3",
                source: boxed("Server returned 403 Forbidden: <Code>AccessDenied</Code>"),
            },
        );
        assert!(denied.to_string().contains("Access denied"), "{denied}");
        let timeout = map(
            &uri(),
            Subject::Entry,
            object_store::Error::Generic {
                store: "S3",
                source: boxed("error sending request: operation timed out"),
            },
        );
        assert!(
            timeout.to_string().contains("did not answer in time"),
            "{timeout}"
        );
        let region = map(
            &uri(),
            Subject::Entry,
            object_store::Error::Generic {
                store: "S3",
                source: boxed("<Code>PermanentRedirect</Code>"),
            },
        );
        assert!(region.to_string().contains("another region"), "{region}");
        let network = map(
            &uri(),
            Subject::Entry,
            object_store::Error::Generic {
                store: "S3",
                source: boxed(
                    "error sending request for url (https://acct.blob.core.windows.net/c?restype=container&sig=SECRET)",
                ),
            },
        );
        let text = network.to_string();
        assert!(text.contains("Could not connect"), "{text}");
        assert!(!text.contains("SECRET"), "{text}");
    }

    #[test]
    fn a_dns_failure_for_an_azure_account_hints_at_the_account_name() {
        let dns = || {
            RestError::Connect(
                "error sending request for url (https://nosuch.blob.core.windows.net/): dns error: failed to lookup address information: Name or service not known"
                    .to_owned(),
            )
        };
        let azure = CloudUri::parse("azure://nosuch/").unwrap();
        let text = map_rest(&azure, Subject::Root, &dns()).to_string();
        assert!(text.contains("storage account name"), "{text}");
        assert!(text.contains("dns error"), "{text}");
        let s3 = CloudUri::parse("s3://bucket/").unwrap();
        let text = map_rest(&s3, Subject::Root, &dns()).to_string();
        assert!(!text.contains("storage account name"), "{text}");
        let refused = RestError::Connect("connection refused".to_owned());
        let text = map_rest(&azure, Subject::Root, &refused).to_string();
        assert!(!text.contains("storage account name"), "{text}");
    }

    #[test]
    fn rest_errors_map_to_clear_messages() {
        let status = |status: u16, code: &str| RestError::Status {
            status,
            code: (!code.is_empty()).then(|| code.to_owned()),
            message: None,
        };
        let bucket = CloudUri::parse("s3://bucket/").unwrap();
        let text = |error: &RestError, subject| map_rest(&bucket, subject, error).to_string();
        assert!(text(&status(404, "NoSuchBucket"), Subject::Entry).contains("does not exist"));
        assert!(text(&status(409, "BucketNotEmpty"), Subject::Root).contains("not empty"));
        assert!(
            text(&status(409, "BucketAlreadyExists"), Subject::Root).contains("Another account")
        );
        assert!(matches!(
            map_rest(&bucket, Subject::Root, &status(409, "BucketAlreadyOwnedByYou")),
            VfsError::Io { ref source, .. } if source.kind() == io::ErrorKind::AlreadyExists
        ));
        assert!(text(&status(403, ""), Subject::Entry).contains("Access denied"));
        assert!(
            text(&status(403, "SignatureDoesNotMatch"), Subject::Entry)
                .contains("Authentication failed")
        );
        assert!(text(&RestError::Timeout, Subject::Entry).contains("in time"));
        assert!(matches!(
            map_rest(
                &CloudUri::parse("s3://bucket/a").unwrap(),
                Subject::Entry,
                &status(404, "")
            ),
            VfsError::NotFound(_)
        ));
        let connect = RestError::Connect("error for https://h/x?sig=SECRET".to_owned());
        assert!(!text(&connect, Subject::Entry).contains("SECRET"));
    }

    #[test]
    fn secrets_are_redacted() {
        let text = redact(
            "GET https://b.s3.amazonaws.com/k?X-Amz-Signature=abc&X-Amz-Credential=AKIA failed; header Signature=xyz sig=s3cr3t&sv=1",
        );
        assert!(!text.contains("abc") && !text.contains("AKIA"), "{text}");
        assert!(!text.contains("xyz") && !text.contains("s3cr3t"), "{text}");
        assert!(text.contains("https://b.s3.amazonaws.com/k?…"), "{text}");
        let text = redact(
            "<Error><Code>InvalidAccessKeyId</Code><AWSAccessKeyId>AKIDTEST</AWSAccessKeyId></Error> AWSAccessKeyId=AKIDTEST&x=1 Credential=AKIDTEST/20240101/eu/s3/aws4_request, SignedHeaders=host",
        );
        assert!(!text.contains("AKIDTEST"), "{text}");
        assert!(text.contains("InvalidAccessKeyId"), "{text}");
        assert!(
            text.contains("x=1") && text.contains("SignedHeaders=host"),
            "{text}"
        );
    }

    #[test]
    fn details_have_status_code_message_and_no_secrets() {
        let error = map(
            &uri(),
            Subject::Root,
            object_store::Error::Generic {
                store: "S3",
                source: boxed(
                    "Server returned non-2xx status code: 403 Forbidden: <Error><Code>AccessDenied</Code><Message>Access Denied</Message><StringToSign>LEAK</StringToSign></Error> Authorization: AWS4 Credential=LEAK2\nnext",
                ),
            },
        );
        assert!(error.to_string().contains("Access denied"), "{error}");
        let detail = detail_of(&error).expect("details");
        assert!(detail.contains("HTTP status: 403"), "{detail}");
        assert!(detail.contains("Error code: AccessDenied"), "{detail}");
        assert!(detail.contains("Message: Access Denied"), "{detail}");
        assert!(!detail.contains("LEAK"), "{detail}");
        assert!(detail.contains("next"), "{detail}");
        let rest = map_rest(
            &uri(),
            Subject::Root,
            &RestError::Connect("dns error: failed to lookup address".to_owned()),
        );
        assert!(detail_of(&rest).is_some_and(|text| text.contains("dns error")));
        assert!(detail_of(&VfsError::Unsupported).is_none());
    }
}
