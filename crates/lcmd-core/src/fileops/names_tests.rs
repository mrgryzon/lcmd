use super::{fitted, name_problem, propose_name};
use crate::Location;
use crate::Vfs;
use crate::vfs::{NameLength, NameRules};

fn windows() -> NameRules {
    NameRules::windows()
}

#[test]
fn every_refusal_has_a_reason_and_a_good_name_none() {
    let info = crate::LocalVfs.info(&Location::local("/"));
    for name in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
        assert!(name_problem(name, None, false).is_some(), "{name:?}");
        assert!(name_problem(name, Some(&info), false).is_some(), "{name:?}");
    }
    assert_eq!(name_problem("fine.txt", None, false), None);
    let mut fat = info;
    fat.traits.names = windows();
    for name in ["a:b", "what?", "CON", "nul.txt", "end.", "end "] {
        assert!(name_problem(name, Some(&fat), false).is_some(), "{name:?}");
        assert_eq!(name_problem(name, None, false), None, "{name:?}");
    }
    assert!(name_problem(&"x".repeat(300), Some(&fat), false).is_some());
    let taken = name_problem("a.txt", Some(&fat), true).unwrap();
    assert!(taken.contains("a.txt"), "{taken}");
}

#[test]
fn proposals_are_taken_by_the_rules() {
    for (name, expected) in [
        ("a:b?.txt", "a_b_.txt"),
        ("end. . ", "end"),
        ("...", "_"),
        ("CON", "CON_"),
        ("nul.tar.gz", "nul_.tar.gz"),
    ] {
        assert_eq!(propose_name(name, &windows()), expected, "{name:?}");
    }
    let long = propose_name(&format!("{}.txt", "é".repeat(300)), &NameRules::posix());
    assert_eq!(long.rsplit_once('.').unwrap().1, "txt", "{long}");
    assert!(NameRules::posix().validate(&long).is_ok(), "{long}");
}

proptest::proptest! {
    #[test]
    fn a_proposal_is_always_valid(name in "\\PC{1,300}") {
        for rules in [NameRules::windows(), NameRules::posix()] {
            let proposal = propose_name(&name, &rules);
            proptest::prop_assert!(rules.validate(&proposal).is_ok(), "{proposal:?}");
        }
    }
}

#[test]
fn a_suffix_fits_within_the_limit() {
    let mut rules = NameRules::posix();
    rules.max_length = Some(NameLength::Bytes(10));
    assert_eq!(fitted("abcdefghij", " (2).txt", &rules), "ab (2).txt");
}

#[test]
fn a_long_name_is_not_quoted_whole_under_its_field() {
    let name = format!("start-{}-end.txt", "x".repeat(300));
    let mut fat = crate::LocalVfs.info(&Location::local("/"));
    fat.traits.names = windows();
    for reason in [
        name_problem(&name, Some(&fat), false).unwrap(),
        name_problem(&name, None, true).unwrap(),
    ] {
        assert!(reason.len() < 200, "{reason}");
        assert!(
            reason.contains("start-") && reason.contains("-end.txt"),
            "{reason}"
        );
        assert!(reason.contains('…'), "{reason}");
    }
}
