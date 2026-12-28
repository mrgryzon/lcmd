use super::*;

#[test]
fn entry_color_rules_apply_the_first_matching_mask() {
    let rules = compile_color_rules(&[
        ColorRuleConfig {
            mask: "*.rs;*.toml".to_owned(),
            css_class: "entry-color-success".to_owned(),
        },
        ColorRuleConfig {
            mask: "*.rs".to_owned(),
            css_class: "entry-color-error".to_owned(),
        },
    ]);
    assert_eq!(
        color_class_for_entry(&rules, "main.rs"),
        "entry-color-success"
    );
    assert_eq!(color_class_for_entry(&rules, "README"), "");
}

#[test]
fn typical_color_rule_masks_keep_their_meaning() {
    let rule = |mask: &str, class: &str| ColorRuleConfig {
        mask: mask.to_owned(),
        css_class: class.to_owned(),
    };
    let rules = compile_color_rules(&[
        rule("*.tar.gz;*.tgz", "entry-color-accent"),
        rule("|*.bak", "entry-color-success"),
        rule("regex:^v[0-9]+\\.log$", "entry-color-error"),
    ]);
    assert_eq!(
        color_class_for_entry(&rules, "x.tar.gz"),
        "entry-color-accent"
    );
    assert_eq!(color_class_for_entry(&rules, "x.tgz"), "entry-color-accent");
    assert_eq!(
        color_class_for_entry(&rules, "x.txt"),
        "entry-color-success"
    );
    assert_eq!(color_class_for_entry(&rules, "x.bak"), "");
    assert_eq!(
        color_class_for_entry(&rules, "v2.log"),
        "entry-color-success"
    );
    // A literal bracket only changes meaning when it closes a class.
    assert_eq!(color_class_for_entry(&rules, "[x"), "entry-color-success");
}
