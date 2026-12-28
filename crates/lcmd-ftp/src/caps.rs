//! What a server can do: from its `FEAT` and `SYST` answers, corrected by
//! commands it turned out not to know.

use crate::reply::Reply;

/// The facts asked for in `MLSD` listings.
const FACTS: [&str; 6] = [
    "type",
    "size",
    "modify",
    "unix.mode",
    "unix.uid",
    "unix.gid",
];

// Independent facts about a server, each set on its own.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Caps {
    /// `EPSV` works.
    pub(crate) epsv: bool,
    pub(crate) mlsd: bool,
    pub(crate) mlst: bool,
    pub(crate) size: bool,
    pub(crate) mdtm: bool,
    pub(crate) mfmt: bool,
    /// `MDTM time file` sets a time (nothing says so but trying).
    pub(crate) mdtm_sets: bool,
    pub(crate) rest: bool,
    pub(crate) append: bool,
    pub(crate) chmod: bool,
    pub(crate) utf8: bool,
    /// `AUTH TLS` is offered.
    pub(crate) tls: bool,
    /// `LIST -a` shows hidden files (`None`: not tried yet).
    pub(crate) list_all: Option<bool>,
    /// Names and rules of Windows.
    pub(crate) windows: bool,
}

impl Default for Caps {
    /// A server that says nothing about itself: the commands of RFC 959 and
    /// those nearly every server has are tried.
    fn default() -> Self {
        Self {
            epsv: true,
            mlsd: false,
            mlst: false,
            size: true,
            mdtm: true,
            mfmt: false,
            mdtm_sets: true,
            rest: true,
            append: true,
            chmod: true,
            utf8: false,
            tls: false,
            list_all: None,
            windows: false,
        }
    }
}

impl Caps {
    /// The abilities of a `211` reply to `FEAT`, and the `OPTS MLST` argument
    /// that turns on facts the server has but does not show.
    pub(crate) fn from_features(reply: &Reply) -> (Self, Option<String>) {
        let mut caps = Self {
            size: false,
            mdtm: false,
            rest: false,
            ..Self::default()
        };
        let mut options = None;
        let last = reply.lines.len().saturating_sub(1);
        for line in reply.lines.iter().take(last).skip(1) {
            let line = String::from_utf8_lossy(line).trim().to_ascii_lowercase();
            let (word, rest) = line.split_once(' ').unwrap_or((&line, ""));
            match word {
                "mlst" => {
                    caps.mlst = true;
                    caps.mlsd = true;
                    options = wanted_facts(rest);
                }
                "mlsd" => caps.mlsd = true,
                "size" => caps.size = true,
                "mdtm" => caps.mdtm = true,
                "mfmt" => caps.mfmt = true,
                "utf8" => caps.utf8 = true,
                "rest" => caps.rest = true,
                "auth" if rest.split([' ', ';']).any(|kind| kind.starts_with("tls")) => {
                    caps.tls = true;
                }
                _ => {}
            }
        }
        (caps, options)
    }

    /// Notes what `SYST` says.
    pub(crate) fn system(&mut self, reply: &Reply) {
        let text = reply.text().to_ascii_lowercase();
        self.windows = text.contains("windows");
        if self.windows {
            self.chmod = false;
            self.list_all = Some(false);
        }
    }

    /// Whether times are UTC to the second.
    pub(crate) fn exact_times(&self) -> bool {
        self.mlsd
    }
}

/// `facts` is `type*;size*;UNIX.mode;`, the shown ones with a star.
fn wanted_facts(facts: &str) -> Option<String> {
    let mut wanted = String::new();
    let mut missing = false;
    for fact in facts.split(';') {
        let name = fact.trim().trim_end_matches('*');
        if FACTS.contains(&name) {
            wanted.push_str(name);
            wanted.push(';');
            missing |= !fact.ends_with('*');
        }
    }
    missing.then_some(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn features(lines: &[&str]) -> Reply {
        let mut all = vec![b"Features:".to_vec()];
        all.extend(lines.iter().map(|line| line.as_bytes().to_vec()));
        all.push(b"End".to_vec());
        Reply {
            code: 211,
            lines: all,
        }
    }

    #[test]
    fn features_of_known_servers() {
        // ProFTPD.
        let (caps, options) = Caps::from_features(&features(&[
            " AUTH TLS",
            " MDTM",
            " MFMT",
            " MLST modify*;perm*;size*;type*;unique*;UNIX.group*;UNIX.mode*;",
            " REST STREAM",
            " SIZE",
            " UTF8",
        ]));
        assert!(caps.mlsd && caps.mlst && caps.mfmt && caps.size && caps.utf8 && caps.tls);
        assert_eq!(options, None);
        // vsftpd.
        let (caps, _) = Caps::from_features(&features(&[
            " AUTH TLS",
            " EPRT",
            " EPSV",
            " MDTM",
            " PASV",
            " PBSZ",
            " PROT",
            " REST STREAM",
            " SIZE",
            " TVFS",
        ]));
        assert!(!caps.mlsd && !caps.mfmt && caps.rest && caps.mdtm && !caps.exact_times());
        // Facts that are there but not shown are asked for.
        let (_, options) = Caps::from_features(&features(&[
            " MLST Type*;Size;Modify*;UNIX.mode;media-type;",
        ]));
        assert_eq!(options.as_deref(), Some("type;size;modify;unix.mode;"));
        // Nothing at all.
        let (caps, options) = Caps::from_features(&Reply {
            code: 211,
            lines: vec![b"no features".to_vec()],
        });
        assert!(!caps.size && !caps.rest && options.is_none());
    }
}
