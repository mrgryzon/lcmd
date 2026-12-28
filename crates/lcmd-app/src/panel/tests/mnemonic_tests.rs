use super::parse_mnemonic;

#[test]
fn mnemonic_parsing() {
    assert_eq!(
        parse_mnemonic("Open as _administrator"),
        (
            "Open as <u>a</u>dministrator".to_owned(),
            "Open as administrator".to_owned(),
            Some('a')
        )
    );
    assert_eq!(
        parse_mnemonic("Retry"),
        ("Retry".to_owned(), "Retry".to_owned(), None)
    );
    // Nothing after the underscore: no letter, no panic.
    assert_eq!(
        parse_mnemonic("Retry_"),
        ("Retry".to_owned(), "Retry".to_owned(), None)
    );
    assert_eq!(parse_mnemonic("_"), (String::new(), String::new(), None));
    // Only the first underscore counts; markup characters are escaped.
    let (markup, plain, letter) = parse_mnemonic("__a & b");
    assert_eq!(
        (markup.as_str(), plain.as_str(), letter),
        ("<u>_</u>a &amp; b", "_a & b", Some('_'))
    );
    // A letter outside ASCII.
    assert_eq!(
        parse_mnemonic("Als _Ärger öffnen"),
        (
            "Als <u>Ä</u>rger öffnen".to_owned(),
            "Als Ärger öffnen".to_owned(),
            Some('Ä')
        )
    );
}
