//! A server on this computer stands in for GitHub.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

use super::*;

/// Answers one request with `answer` and hands out what was asked.
fn server(answer: Vec<u8>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    let (sent, received) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut piece = [0; 1024];
        while !request.windows(4).any(|end| end == b"\r\n\r\n") {
            let read = stream.read(&mut piece).unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&piece[..read]);
        }
        sent.send(String::from_utf8_lossy(&request).into_owned())
            .unwrap();
        // The client may close before an answer it refuses is all sent.
        let _ = stream.write_all(&answer);
    });
    (url, received)
}

fn answer(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut answer = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    answer.extend_from_slice(body);
    answer
}

fn ask(url: &str) -> Result<Vec<u8>, CheckError> {
    get_within(url, "lcmd/1.2.3", None, Duration::from_secs(60))
}

#[test]
fn the_answer_is_read_and_only_the_version_of_lcmd_is_told() {
    let (url, request) = server(answer("200 OK", "", b"[]"));
    assert_eq!(ask(&url).unwrap(), b"[]");
    let request = request.recv().unwrap().to_ascii_lowercase();
    assert!(
        request.starts_with("get /releases http/1.1\r\n"),
        "{request}"
    );
    let mut names: Vec<&str> = request
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, _)| name)
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["accept", "host", "user-agent"], "{request}");
    assert!(request.contains("user-agent: lcmd/1.2.3\r\n"), "{request}");
}

#[test]
fn refusals_are_told_apart() {
    for (status, headers, expected) in [
        ("404 Not Found", "", CheckError::Status(404)),
        ("403 Forbidden", "", CheckError::Status(403)),
        (
            "403 Forbidden",
            "x-ratelimit-remaining: 0\r\n",
            CheckError::RateLimited,
        ),
        ("429 Too Many Requests", "", CheckError::RateLimited),
        ("500 Internal Server Error", "", CheckError::Status(500)),
    ] {
        let (url, _request) = server(answer(status, headers, b"{}"));
        assert_eq!(ask(&url), Err(expected), "{status} {headers}");
    }
}

#[test]
fn an_answer_over_the_limit_is_not_read_in() {
    let large = vec![b' '; MAX_ANSWER + 1];
    let (url, _request) = server(answer("200 OK", "", &large));
    assert_eq!(ask(&url), Err(CheckError::BadAnswer));
    // Without a length too.
    let mut endless = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
    endless.extend_from_slice(&large);
    let (url, _request) = server(endless);
    assert_eq!(ask(&url), Err(CheckError::BadAnswer));
}

#[test]
fn a_redirect_away_from_https_is_not_followed() {
    let (target, asked) = server(answer("200 OK", "", b"[]"));
    let location = format!("Location: {target}\r\n");
    let (url, _request) = server(answer("302 Found", &location, b""));
    assert!(matches!(ask(&url), Err(CheckError::Unreachable(_))));
    assert!(asked.try_recv().is_err(), "the target was asked");
}

#[test]
fn a_server_that_is_not_there_and_one_that_is_silent() {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", closed.local_addr().unwrap());
    drop(closed);
    assert!(matches!(ask(&url), Err(CheckError::Unreachable(_))));

    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", silent.local_addr().unwrap());
    assert_eq!(
        get_within(&url, "lcmd", None, Duration::from_millis(200)),
        Err(CheckError::TimedOut)
    );
}
