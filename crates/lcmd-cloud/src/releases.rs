//! The request of the update check: one `GET` of GitHub's public API, with no
//! token. Here because the workspace's HTTPS client is here; what the answer
//! means is in `lcmd_core::updates`.

use std::time::Duration;

use lcmd_core::updates::{CheckError, MAX_ANSWER};

/// The longest a request may take, redirects included.
const TIMEOUT: Duration = Duration::from_secs(20);
const MOST_REDIRECTS: usize = 3;

/// Reads `url`, at most [`MAX_ANSWER`] bytes of it. The only things sent
/// about the program are `user_agent`. Certificates are checked by the
/// system's verifier; redirects are followed to HTTPS only. Blocks: call it
/// on a worker thread.
///
/// # Errors
/// Why there is no answer.
pub fn get(url: &str, user_agent: &str, proxy: Option<&str>) -> Result<Vec<u8>, CheckError> {
    get_within(url, user_agent, proxy, TIMEOUT)
}

fn get_within(
    url: &str,
    user_agent: &str,
    proxy: Option<&str>,
    timeout: Duration,
) -> Result<Vec<u8>, CheckError> {
    crate::config::install_tls_provider();
    let redirects = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.url().scheme() != "https" {
            attempt.error("redirect away from HTTPS")
        } else if attempt.previous().len() > MOST_REDIRECTS {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    });
    let mut client = reqwest::Client::builder()
        .timeout(timeout)
        .user_agent(user_agent)
        // No address of one request in the next.
        .referer(false)
        .redirect(redirects);
    if let Some(proxy) = proxy.and_then(|proxy| reqwest::Proxy::https(proxy).ok()) {
        client = client.proxy(proxy);
    }
    let client = client.build().map_err(|error| failure(&error))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| CheckError::Unreachable(error.to_string()))?;
    runtime.block_on(async move {
        let mut response = client
            .get(url)
            .header("accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|error| failure(&error))?;
        let status = response.status().as_u16();
        let header = |name| response.headers().get(name).and_then(|v| v.to_str().ok());
        if status == 429
            || status == 403
                && (header("x-ratelimit-remaining") == Some("0") || header("retry-after").is_some())
        {
            return Err(CheckError::RateLimited);
        }
        if status != 200 {
            return Err(CheckError::Status(status));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_ANSWER as u64)
        {
            return Err(CheckError::BadAnswer);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| failure(&error))? {
            if body.len() + chunk.len() > MAX_ANSWER {
                return Err(CheckError::BadAnswer);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    })
}

fn failure(error: &reqwest::Error) -> CheckError {
    if error.is_timeout() {
        return CheckError::TimedOut;
    }
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    CheckError::Unreachable(crate::error::redact(&text))
}

#[cfg(test)]
#[path = "releases_tests.rs"]
mod tests;
