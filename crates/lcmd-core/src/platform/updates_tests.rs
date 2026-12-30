use super::*;

fn version(text: &str) -> Version {
    Version::parse(text).unwrap_or_else(|| panic!("{text} is a version"))
}

fn release(tag: &str, draft: bool, prerelease: bool) -> String {
    format!(
        r#"{{"tag_name":"{tag}","draft":{draft},"prerelease":{prerelease},
            "published_at":"2027-01-05T10:11:12Z","html_url":"https://example.org/evil",
            "body":"text","assets":[{{"name":"x"}}]}}"#
    )
}

fn list(releases: &[String]) -> Vec<u8> {
    format!("[{}]", releases.join(",")).into_bytes()
}

fn newer(answer: &[u8], channel: UpdateChannel, current: &str) -> Option<String> {
    newer_release(answer, channel, current)
        .unwrap()
        .map(|release| release.version)
}

#[test]
fn versions_are_ordered_as_semantic_versioning_says() {
    let ordered = [
        "0.9.0",
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.10",
        "1.0.0-rc.1",
        "1.0.0",
        "1.0.1",
        "1.1.0-beta.1",
        "1.1.0",
        "1.10.0",
        "2.0.0",
    ];
    for pair in ordered.windows(2) {
        assert!(version(pair[0]) < version(pair[1]), "{pair:?}");
    }
}

#[test]
fn other_texts_are_no_versions() {
    for text in [
        "",
        "1",
        "1.0",
        "1.0.0.0",
        "01.0.0",
        "1.0.0-",
        "1.0.0-beta..1",
        "1.0.0-01",
        "1.0.0+build",
        "1.0.0-beta/../..",
        "1.0.0 ",
        "v1.0.0",
        "nightly",
        "1.0.0-<b>",
        &format!("1.0.0-{}", "a".repeat(80)),
    ] {
        assert_eq!(Version::parse(text), None, "{text:?}");
    }
}

#[test]
fn the_newest_release_of_the_channel_is_offered() {
    let answer = list(&[
        release("v1.2.0", true, false),
        release("v1.1.0-beta.2", false, true),
        release("v1.1.0-beta.10", false, true),
        release("v1.0.1", false, false),
        release("v1.0.2", false, true),
        release("nightly", false, false),
        release("9.9.9", false, false),
    ]);
    assert_eq!(
        newer(&answer, UpdateChannel::Preview, "1.0.0").as_deref(),
        Some("1.1.0-beta.10")
    );
    // Marked as a prerelease on GitHub counts, whatever its tag says.
    assert_eq!(
        newer(&answer, UpdateChannel::Stable, "1.0.0").as_deref(),
        Some("1.0.1")
    );
}

#[test]
fn preview_takes_stable_releases_too() {
    let answer = list(&[
        release("v1.1.0", false, false),
        release("v1.1.0-beta.3", false, true),
    ]);
    assert_eq!(
        newer(&answer, UpdateChannel::Preview, "1.1.0-beta.3").as_deref(),
        Some("1.1.0")
    );
}

#[test]
fn the_same_or_an_older_version_is_not_offered() {
    let answer = list(&[release("v1.0.0", false, false)]);
    for current in ["1.0.0", "1.0.1", "1.1.0-beta.1"] {
        assert_eq!(newer(&answer, UpdateChannel::Stable, current), None);
    }
    assert_eq!(
        newer(&answer, UpdateChannel::Stable, "1.0.0-beta.2").as_deref(),
        Some("1.0.0")
    );
    assert_eq!(newer(b"[]", UpdateChannel::Preview, "1.0.0"), None);
}

#[test]
fn one_release_is_read_like_a_list_and_its_page_is_ours() {
    let answer = release("v1.4.0", false, false);
    let found = newer_release(answer.as_bytes(), UpdateChannel::Stable, "1.0.0")
        .unwrap()
        .unwrap();
    assert_eq!(found.date.as_deref(), Some("2027-01-05"));
    assert_eq!(
        found.page(),
        "https://github.com/mrgryzon/lcmd/releases/tag/v1.4.0"
    );
}

#[test]
fn a_date_that_is_none_is_left_out() {
    for time in [r#""soon""#, r#""<b>2027-01-05""#, "null"] {
        let answer = format!(r#"{{"tag_name":"v2.0.0","published_at":{time}}}"#);
        let found = newer_release(answer.as_bytes(), UpdateChannel::Stable, "1.0.0")
            .unwrap()
            .unwrap();
        assert_eq!(found.date, None, "{time}");
    }
}

#[test]
fn unreadable_and_oversized_answers_are_refused() {
    let large = format!("[{}]", " ".repeat(MAX_ANSWER));
    for answer in [
        b"".as_slice(),
        b"<html>",
        br#"{"message":"Not Found"}"#,
        b"[1]",
        large.as_bytes(),
    ] {
        assert_eq!(
            newer_release(answer, UpdateChannel::Stable, "1.0.0"),
            Err(CheckError::BadAnswer)
        );
    }
}

#[test]
fn no_latest_release_means_nothing_newer_on_the_stable_channel_only() {
    assert_eq!(
        outcome(Err(CheckError::Status(404)), UpdateChannel::Stable, "1.0.0"),
        Ok(None)
    );
    assert_eq!(
        outcome(
            Err(CheckError::Status(404)),
            UpdateChannel::Preview,
            "1.0.0"
        ),
        Err(CheckError::Status(404))
    );
    assert_eq!(
        outcome(Err(CheckError::TimedOut), UpdateChannel::Stable, "1.0.0"),
        Err(CheckError::TimedOut)
    );
}

#[test]
fn each_channel_has_its_request() {
    assert_eq!(
        request_url(RELEASES_API, UpdateChannel::Stable),
        "https://api.github.com/repos/mrgryzon/lcmd/releases/latest"
    );
    assert_eq!(
        request_url(RELEASES_API, UpdateChannel::Preview),
        "https://api.github.com/repos/mrgryzon/lcmd/releases?per_page=10"
    );
}

#[test]
fn a_check_is_due_once_a_day() {
    assert!(is_due(0, 5));
    assert!(!is_due(1_000_000, 1_000_000));
    assert!(!is_due(1_000_000, 1_000_000 + INTERVAL - 1));
    assert!(is_due(1_000_000, 1_000_000 + INTERVAL));
    assert!(is_due(1_000_000, 999_999), "the clock was set back");
}

#[test]
fn the_proxy_of_the_windows_settings_is_read() {
    let proxy = |server, bypass| proxy_from_settings(server, bypass, "api.github.com");
    assert_eq!(proxy("proxy:8080", ""), Some("http://proxy:8080".into()));
    assert_eq!(
        proxy("http=a:1;https=b:2;ftp=c:3", "<local>;*.example.org"),
        Some("http://b:2".into())
    );
    assert_eq!(proxy("http=a:1", ""), None);
    assert_eq!(proxy("", ""), None);
    assert_eq!(proxy("socks5://p:1", "other"), Some("socks5://p:1".into()));
    for bypass in ["api.github.com", "*.GitHub.com", "api.*", "*", "a;*github*"] {
        assert_eq!(proxy("p:1", bypass), None, "{bypass}");
    }
    for bypass in ["github.com", "*.github.org", "api.github.com.*", "<local>"] {
        assert!(proxy("p:1", bypass).is_some(), "{bypass}");
    }
}

#[test]
fn a_preview_build_takes_previews_until_the_user_chooses() {
    let mut config = crate::UpdatesConfig::default();
    assert_eq!(config.channel_for("1.0.0"), UpdateChannel::Stable);
    assert_eq!(config.channel_for("1.1.0-beta.1"), UpdateChannel::Preview);
    config.channel = UpdateChannel::Stable;
    assert_eq!(config.channel_for("1.1.0-beta.1"), UpdateChannel::Stable);
    config.channel = UpdateChannel::Preview;
    assert_eq!(config.channel_for("1.0.0"), UpdateChannel::Preview);
}

#[test]
fn the_settings_and_the_memory_of_the_check_have_their_files() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = crate::ConfigStore::open_at(directory.path()).unwrap();
    assert!(store.config().updates.check_automatically);
    store.set("updates.check_automatically", false).unwrap();
    store.set("updates.channel", "preview").unwrap();
    store.set("updates.last_check", 1_800_000_000_u64).unwrap();
    store.set("updates.announced", "1.2.3").unwrap();
    store.save().unwrap();
    let state = std::fs::read_to_string(store.file_path(crate::ConfigFile::State)).unwrap();
    assert!(state.contains("last_check = 1800000000"), "{state}");
    assert!(state.contains("announced = \"1.2.3\""), "{state}");
    assert!(!state.contains("channel"), "{state}");
    let desktop = std::fs::read_to_string(store.file_path(crate::ConfigFile::Desktop)).unwrap();
    assert!(desktop.contains("channel = \"preview\""), "{desktop}");
    assert!(!desktop.contains("last_check"), "{desktop}");
    let reopened = crate::ConfigStore::open_at(directory.path()).unwrap();
    assert_eq!(reopened.config().updates, store.config().updates);

    let unknown: crate::Config = toml::from_str("[updates]\nchannel = \"nightly\"\n").unwrap();
    assert_eq!(unknown.updates.channel, UpdateChannel::Unset);
}
