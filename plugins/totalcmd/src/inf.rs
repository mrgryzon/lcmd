//! `pluginst.inf`, which comes with plugins for Total Commander and tells it how to
//! install them.

/// What is used of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inf {
    /// `wcx`, `wfx`, `wdx` or `wlx`.
    pub kind: Option<String>,
    /// The name of the 32-bit plugin.
    pub file: Option<String>,
    pub description: Option<String>,
    /// Suffixes without the dot, in lower case.
    pub suffixes: Vec<String>,
}

/// The name of the file.
pub const FILE_NAME: &str = "pluginst.inf";

/// Reads the text of the file, which is untrusted; whatever is odd is skipped. As for
/// Windows, the first of several equal keys counts.
pub fn parse(bytes: &[u8]) -> Inf {
    let mut inf = Inf::default();
    let mut inside = false;
    // Without the mark some editors put at the start of UTF-8.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    for line in bytes.split(|byte| matches!(byte, b'\r' | b'\n')) {
        // Many files are in some old code page, which nothing tells: a line that is not
        // UTF-8, usually a description, is left out.
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        let line = line.trim();
        if line.starts_with('[') {
            inside = line.eq_ignore_ascii_case("[plugininstall]");
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| inside) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "type" => _ = inf.kind.get_or_insert_with(|| value.to_ascii_lowercase()),
            "file" => _ = inf.file.get_or_insert_with(|| value.to_owned()),
            "description" => _ = inf.description.get_or_insert_with(|| value.to_owned()),
            "defaultextension" if inf.suffixes.is_empty() => {
                inf.suffixes = value
                    .split([',', ';', ' '])
                    .map(|suffix| suffix.trim_start_matches(['*', '.']).to_lowercase())
                    .filter(|suffix| !suffix.is_empty() && !suffix.contains(['/', '\\']))
                    .collect();
            }
            _ => {}
        }
    }
    inf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_used_keys_are_found_in_their_section() {
        let text = "\u{feff}\r\n\r\n; made by hand\r\n[other]\r\ntype=wlx\r\n[PluginInstall]\r\n\
                    Description = Opens x\r\ndescriptionpol=Otwiera x\r\ntype=WCX\r\n\
                    file=x.wcx\r\ndefaultdir=plugins\\wcx\\x\r\n\
                    defaultextension=.Xyz, abc,,IMG,a\\b\r\nversion\r\n\
                    description=Again\ntype=wfx\ndefaultextension=other";
        assert_eq!(
            parse(text.as_bytes()),
            Inf {
                kind: Some("wcx".into()),
                file: Some("x.wcx".into()),
                description: Some("Opens x".into()),
                suffixes: vec!["xyz".into(), "abc".into(), "img".into()],
            }
        );
        assert_eq!(parse(b"\xff\xfe\0[\0"), Inf::default());
        assert_eq!(parse(b"type=wcx"), Inf::default());
    }

    #[test]
    fn a_text_in_an_unknown_code_page_is_left_out() {
        let inf = parse(b"[plugininstall]\ndescription=\xd0\xe0\xf1\xef\ntype=wcx\n");
        assert_eq!((inf.description, inf.kind), (None, Some("wcx".into())));
    }
}
