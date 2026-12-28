//! AWS Signature Version 4 (header form), as S3 and S3-compatible servers
//! expect: <https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-create-signed-request.html>.
//!
//! The path is encoded once (S3 does not double-encode and does not normalize
//! `.` segments; keys never contain them here).

use std::fmt::Write as _;
use std::time::SystemTime;

use ring::{digest, hmac};

use super::{AwsKeys, Request, encode, time};

/// The hash of an empty payload.
pub(crate) const EMPTY_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
}

/// Trims a header value and folds runs of spaces into one.
fn canonical_value(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The canonical request and the signed header list of `request` (which
/// already carries every header to sign except `host`).
pub(crate) fn canonical_request(request: &Request, payload_hash: &str) -> (String, String) {
    let mut query: Vec<(String, String)> = request
        .query
        .iter()
        .map(|(name, value)| (encode(name), encode(value)))
        .collect();
    query.sort();
    let query = query
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let mut headers: Vec<(String, String)> = request
        .headers
        .iter()
        .filter(|(name, _)| name != "host" && name != "authorization")
        .map(|(name, value)| (name.to_ascii_lowercase(), canonical_value(value)))
        .collect();
    headers.push(("host".to_owned(), request.endpoint.host_header()));
    headers.sort();
    let mut canonical_headers = String::new();
    for (name, value) in &headers {
        let _ = writeln!(canonical_headers, "{name}:{value}");
    }
    let signed_headers = headers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    (
        format!(
            "{}\n{}\n{query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
            request.method.as_str(),
            request.encoded_path(),
        ),
        signed_headers,
    )
}

/// The string to sign for a canonical request.
pub(crate) fn string_to_sign(amz_date: &str, scope: &str, canonical_request: &str) -> String {
    format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    )
}

/// The hex signature of `string_to_sign` with the key derived from `secret`.
pub(crate) fn signature(
    secret: &str,
    date: &str,
    region: &str,
    service: &str,
    string_to_sign: &str,
) -> String {
    let key = hmac_sha256(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let key = hmac_sha256(key.as_ref(), region.as_bytes());
    let key = hmac_sha256(key.as_ref(), service.as_bytes());
    let key = hmac_sha256(key.as_ref(), b"aws4_request");
    hex(hmac_sha256(key.as_ref(), string_to_sign.as_bytes()).as_ref())
}

/// Adds `x-amz-date`, the session token (if any) and `Authorization` to
/// `request`. The payload hash is `x-amz-content-sha256` when the request
/// has one (S3 requires it), else the hash of the body.
pub(crate) fn sign(
    request: &mut Request,
    keys: &AwsKeys,
    region: &str,
    service: &str,
    now: SystemTime,
) {
    let amz_date = time::amz_date(now);
    let date = &amz_date[..8];
    request.set_header("x-amz-date", &amz_date);
    if let Some(token) = &keys.token {
        request.set_header("x-amz-security-token", token);
    }
    let payload_hash = request
        .header_value("x-amz-content-sha256")
        .map_or_else(|| sha256_hex(&request.body), str::to_owned);
    let (canonical, signed_headers) = canonical_request(request, &payload_hash);
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let to_sign = string_to_sign(&amz_date, &scope, &canonical);
    let signature = signature(&keys.secret, date, region, service, &to_sign);
    request.set_header(
        "authorization",
        &format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
            keys.key_id
        ),
    );
}

#[cfg(test)]
mod tests {
    use reqwest::Method;
    use zeroize::Zeroizing;

    use super::super::Endpoint;
    use super::*;

    fn keys(id: &str, secret: &str) -> AwsKeys {
        AwsKeys {
            key_id: id.to_owned(),
            secret: Zeroizing::new(secret.to_owned()),
            token: None,
        }
    }

    /// The test suite's credentials, date and service
    /// (`aws-c-auth/tests/aws-signing-test-suite/v4`, from the AWS Signature Version 4 test
    /// suite).
    fn suite(request: Request) -> (String, String, String) {
        let mut request = request;
        // 2015-08-30T12:36:00Z
        let now = time::at(1_440_938_160);
        let (canonical, _) = {
            let mut probe = request.clone();
            probe.set_header("x-amz-date", "20150830T123600Z");
            canonical_request(&probe, EMPTY_SHA256)
        };
        sign(
            &mut request,
            &keys("AKIDEXAMPLE", "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"),
            "us-east-1",
            "service",
            now,
        );
        let authorization = request.header_value("authorization").unwrap().to_owned();
        let to_sign = string_to_sign(
            "20150830T123600Z",
            "20150830/us-east-1/service/aws4_request",
            &canonical,
        );
        (canonical, to_sign, authorization)
    }

    fn example() -> Endpoint {
        Endpoint::parse("https://example.amazonaws.com").unwrap()
    }

    #[test]
    fn get_vanilla() {
        let (canonical, to_sign, authorization) = suite(Request::new(Method::GET, &example()));
        assert_eq!(
            canonical,
            "GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:20150830T123600Z\n\nhost;x-amz-date\ne3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            to_sign,
            "AWS4-HMAC-SHA256\n20150830T123600Z\n20150830/us-east-1/service/aws4_request\nbb579772317eb040ac9ed261061d46c1f17a8133879d6129b6e1c25292927e63"
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    #[test]
    fn get_vanilla_query_order_key_case() {
        let request = Request::new(Method::GET, &example())
            .query("Param2", "value2")
            .query("Param1", "value1");
        let (canonical, to_sign, authorization) = suite(request);
        assert!(
            canonical.starts_with("GET\n/\nParam1=value1&Param2=value2\n"),
            "{canonical}"
        );
        assert!(
            to_sign.ends_with("816cd5b414d056048ba4f7c5386d6e0533120fb1fcfa93762cf0fc39e2cf19e0")
        );
        assert!(authorization.ends_with(
            "Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
        ));
    }

    #[test]
    fn get_vanilla_query_unreserved() {
        let unreserved = "-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
        let request = Request::new(Method::GET, &example()).query(unreserved, unreserved);
        let (_, to_sign, authorization) = suite(request);
        assert!(
            to_sign.ends_with("c30d4703d9f799439be92736156d47ccfb2d879ddf56f5befa6d1d6aab979177")
        );
        assert!(authorization.ends_with(
            "Signature=9c3e54bfcdf0b19771a7f523ee5669cdf59bc7cc0884027167c21bb143a40197"
        ));
    }

    #[test]
    fn get_utf8() {
        let request = Request::new(Method::GET, &example()).segment("ሴ");
        let (canonical, _, authorization) = suite(request);
        assert!(canonical.starts_with("GET\n/%E1%88%B4\n"), "{canonical}");
        assert!(authorization.ends_with(
            "Signature=8318018e0b0f223aa2bbf98705b62bb787dc9c0e678f255a891fd03141be5d85"
        ));
    }

    /// "Example: GET Object" of the S3 API reference ("Signature Calculations
    /// for the Authorization Header").
    #[test]
    fn s3_get_object_example() {
        let endpoint = Endpoint::parse("https://examplebucket.s3.amazonaws.com").unwrap();
        let mut request = Request::new(Method::GET, &endpoint)
            .key("test.txt")
            .header("range", "bytes=0-9")
            .header("x-amz-content-sha256", EMPTY_SHA256);
        // 2013-05-24T00:00:00Z
        sign(
            &mut request,
            &keys(
                "AKIAIOSFODNN7EXAMPLE",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            ),
            "us-east-1",
            "s3",
            time::at(1_369_353_600),
        );
        let (canonical, signed) = canonical_request(&request, EMPTY_SHA256);
        assert_eq!(signed, "host;range;x-amz-content-sha256;x-amz-date");
        assert_eq!(
            sha256_hex(canonical.as_bytes()),
            "7344ae5b7ee6c3e7e6b0fe0640412a37625d1fbfff95c48bbb2dc43964946972"
        );
        assert_eq!(
            request.header_value("authorization"),
            Some(
                "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            )
        );
    }

    #[test]
    fn session_tokens_are_signed_and_secrets_stay_out() {
        let mut request = Request::new(Method::GET, &example());
        let mut with_token = keys("AKID", "very-secret");
        with_token.token = Some(Zeroizing::new("token".to_owned()));
        sign(&mut request, &with_token, "eu-west-1", "s3", time::at(0));
        let authorization = request.header_value("authorization").unwrap();
        assert!(authorization.contains("SignedHeaders=host;x-amz-date;x-amz-security-token"));
        assert!(!authorization.contains("very-secret"));
        assert_eq!(request.header_value("x-amz-security-token"), Some("token"));
    }
}
