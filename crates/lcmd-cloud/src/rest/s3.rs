//! S3 requests over the REST layer: `ListBuckets`, `CreateBucket`,
//! `DeleteBucket` and folder markers (`PutObject`, `HeadObject`,
//! `DeleteObject` of `key/`).

use std::sync::Arc;

use reqwest::Method;

use super::sigv4::{EMPTY_SHA256, sha256_hex};
use super::{Endpoint, MAX_PAGES, Request, RestError, Signer, Transport, marker_key, xml};

/// One S3 account at one endpoint.
#[derive(Debug)]
pub(crate) struct S3Service {
    transport: Arc<Transport>,
    signer: Signer,
    /// The service endpoint (`ListBuckets` goes to its root).
    endpoint: Endpoint,
    /// Buckets in the path instead of the host name.
    path_style: bool,
    region: String,
}

impl S3Service {
    pub(crate) fn new(
        transport: Arc<Transport>,
        signer: Signer,
        endpoint: Endpoint,
        path_style: bool,
        region: String,
    ) -> Self {
        Self {
            transport,
            signer,
            endpoint,
            path_style,
            region,
        }
    }

    /// The default endpoint of AWS for `region`.
    pub(crate) fn aws_endpoint(region: &str) -> Result<Endpoint, RestError> {
        Endpoint::parse(&format!("https://s3.{region}.amazonaws.com"))
    }

    /// A request to the service root.
    fn service_request(&self, method: Method) -> Request {
        with_payload_hash(Request::new(method, &self.endpoint))
    }

    /// A request to `bucket` (path-style, or virtual-hosted; bucket names with
    /// dots cannot be host names under TLS).
    fn bucket_request(&self, method: Method, bucket: &str) -> Request {
        let request = if self.path_style || bucket.contains('.') {
            Request::new(method, &self.endpoint).segment(bucket)
        } else {
            Request::new(method, &self.endpoint.with_host_label(bucket))
        };
        with_payload_hash(request)
    }

    async fn send(&self, request: &Request) -> Result<super::Response, RestError> {
        self.transport.send(request, &self.signer).await
    }

    /// The names of the account's buckets (following continuation tokens).
    pub(crate) async fn list_buckets(&self) -> Result<Vec<String>, RestError> {
        let mut names = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = self.service_request(Method::GET);
            if let Some(token) = &token {
                request = request.query("continuation-token", token);
            }
            let response = self.send(&request).await?;
            let page = xml::texts(
                &response.body,
                &["ListAllMyBucketsResult", "Buckets", "Bucket", "Name"],
            )
            .map_err(|problem| RestError::Invalid(problem.0))?;
            names.extend(page);
            if names.len() > xml::MAX_ITEMS {
                return Err(RestError::Invalid("too many buckets".to_owned()));
            }
            token = xml::first_text(
                &response.body,
                &["ListAllMyBucketsResult", "ContinuationToken"],
            )
            .map_err(|problem| RestError::Invalid(problem.0))?
            .filter(|token| !token.is_empty());
            if token.is_none() {
                return Ok(names);
            }
        }
        Err(RestError::Invalid("too many pages of buckets".to_owned()))
    }

    /// Creates `bucket` in the configured region. Not retried: a retry after a
    /// lost answer would report the bucket as existing.
    pub(crate) async fn create_bucket(&self, bucket: &str) -> Result<(), RestError> {
        let mut request = self.bucket_request(Method::PUT, bucket).no_retry();
        // us-east-1 takes no location constraint; "auto" (Cloudflare R2) is
        // no region.
        if !matches!(self.region.as_str(), "us-east-1" | "auto" | "") {
            let body = format!(
                "<CreateBucketConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><LocationConstraint>{}</LocationConstraint></CreateBucketConfiguration>",
                self.region
            );
            request.set_header("x-amz-content-sha256", &sha256_hex(body.as_bytes()));
            request.set_header("content-type", "application/xml");
            request = request.body(body);
        }
        self.send(&request).await.map(|_| ())
    }

    /// Deletes the (empty) bucket.
    pub(crate) async fn delete_bucket(&self, bucket: &str) -> Result<(), RestError> {
        let request = self.bucket_request(Method::DELETE, bucket);
        self.send(&request).await.map(|_| ())
    }

    pub(crate) async fn put_marker(&self, bucket: &str, key: &str) -> Result<(), RestError> {
        let request = self
            .bucket_request(Method::PUT, bucket)
            .key(&marker_key(key))
            .header("content-type", "application/x-directory");
        self.send(&request).await.map(|_| ())
    }

    pub(crate) async fn marker_exists(&self, bucket: &str, key: &str) -> Result<bool, RestError> {
        let request = self
            .bucket_request(Method::HEAD, bucket)
            .key(&marker_key(key));
        match self.send(&request).await {
            Ok(_) => Ok(true),
            Err(error) if error.status() == Some(404) => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn delete_marker(&self, bucket: &str, key: &str) -> Result<(), RestError> {
        let request = self
            .bucket_request(Method::DELETE, bucket)
            .key(&marker_key(key));
        match self.send(&request).await {
            Ok(_) => Ok(()),
            Err(error) if error.status() == Some(404) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// S3 wants the payload hash in a header; every request starts without a
/// body (a body sets its own hash).
fn with_payload_hash(request: Request) -> Request {
    request.header("x-amz-content-sha256", EMPTY_SHA256)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Timeouts;

    fn service(path_style: bool) -> S3Service {
        S3Service::new(
            Arc::new(Transport::new(&Timeouts::default()).unwrap()),
            Signer::Anonymous,
            Endpoint::parse("http://localhost:9000").unwrap(),
            path_style,
            "us-east-1".to_owned(),
        )
    }

    #[test]
    fn buckets_are_addressed_by_path_or_host() {
        let path = service(true);
        assert_eq!(
            path.bucket_request(Method::PUT, "photos")
                .key(&marker_key("a b"))
                .url(),
            "http://localhost:9000/photos/a%20b/"
        );
        let host = service(false);
        assert_eq!(
            host.bucket_request(Method::GET, "photos").url(),
            "http://photos.localhost:9000/"
        );
        assert_eq!(
            host.bucket_request(Method::GET, "my.photos").url(),
            "http://localhost:9000/my.photos"
        );
        assert_eq!(
            host.service_request(Method::GET).url(),
            "http://localhost:9000/"
        );
        assert_eq!(
            S3Service::aws_endpoint("eu-central-1")
                .unwrap()
                .host_header(),
            "s3.eu-central-1.amazonaws.com"
        );
    }
}
