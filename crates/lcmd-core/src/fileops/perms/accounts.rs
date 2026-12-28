//! Users and groups: names for ids, the choices an owner or group editor offers, and
//! whether this process may change owners and groups.
//!
//! Lookups by id or name go through the C library (`getpwuid_r`, `getgrnam_r`, …), so
//! they see NSS sources such as LDAP or systemd-homed. Listing every user or group
//! uses `getent` (NSS as well) and falls back to `/etc/passwd` and `/etc/group`.
//! Calls may block (a network NSS source); keep them off the GTK thread.
//!
//! Changing the owner needs root or `CAP_CHOWN`. Without it a user may change the
//! group of entries they own to a group they belong to.
//!
//! On Windows (and other systems without Unix accounts) everything is a stub: no
//! names, no choices, and the checks refuse with [`DenialCode::Unsupported`].

use crate::n_;
use crate::policy::{Denial, DenialCode};

/// A user or a group.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Account {
    pub id: u32,
    pub name: String,
}

impl Account {
    /// "name (id)", or the id alone when the account has no name.
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.id.to_string()
        } else {
            format!("{} ({})", self.name, self.id)
        }
    }
}

/// Groups the current user may assign, and why the list is limited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssignableGroups {
    /// Sorted by name.
    pub groups: Vec<Account>,
    /// `None` when every group may be assigned (root or `CAP_CHOWN`); otherwise a
    /// user-facing explanation of the limit.
    pub limited: Option<String>,
}

#[cfg(unix)]
const OWNER_NEEDS_PRIVILEGES: &str = n_!("Only an administrator can change the owner");
#[cfg(unix)]
const GROUPS_LIMITED: &str = n_!("Only groups you belong to can be assigned");
#[cfg(unix)]
const GROUP_NEEDS_OWNER: &str = n_!("Only the owner or an administrator can change the group");
#[cfg(not(unix))]
const UNSUPPORTED: &str = n_!("Owners and groups are not supported on this system");

/// Parses `passwd` or `group` lines (`name:x:id:…`): name and id of every valid line.
pub fn parse_account_lines(text: &str) -> Vec<Account> {
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?.trim();
            let id = fields.nth(1)?.trim().parse().ok()?;
            (!name.is_empty() && !name.starts_with(['+', '-'])).then(|| Account {
                id,
                name: name.to_owned(),
            })
        })
        .collect()
}

/// Whether `CapEff` in `/proc/self/status` text contains `CAP_CHOWN` (bit 0).
pub fn status_has_cap_chown(status: &str) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|value| u64::from_str_radix(value.trim(), 16).ok())
        .is_some_and(|caps| caps & 1 != 0)
}

#[cfg(unix)]
fn sorted_unique(mut accounts: Vec<Account>) -> Vec<Account> {
    accounts.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    accounts.dedup_by(|a, b| a.id == b.id && a.name == b.name);
    accounts
}

#[cfg(unix)]
mod imp {
    use crate::i18n::gettext;
    use nix::unistd::{Gid, Group, Uid, User};

    use super::{
        Account, AssignableGroups, Denial, DenialCode, GROUP_NEEDS_OWNER, GROUPS_LIMITED,
        OWNER_NEEDS_PRIVILEGES, parse_account_lines, sorted_unique, status_has_cap_chown,
    };

    pub fn user_name(uid: u32) -> Option<String> {
        User::from_uid(Uid::from_raw(uid))
            .ok()
            .flatten()
            .map(|user| user.name)
    }

    pub fn group_name(gid: u32) -> Option<String> {
        Group::from_gid(Gid::from_raw(gid))
            .ok()
            .flatten()
            .map(|group| group.name)
    }

    pub fn user_id(name: &str) -> Option<u32> {
        let name = name.trim();
        User::from_name(name)
            .ok()
            .flatten()
            .map(|user| user.uid.as_raw())
            .or_else(|| name.parse().ok().filter(|&id| id != u32::MAX))
    }

    pub fn group_id(name: &str) -> Option<u32> {
        let name = name.trim();
        Group::from_name(name)
            .ok()
            .flatten()
            .map(|group| group.gid.as_raw())
            .or_else(|| name.parse().ok().filter(|&id| id != u32::MAX))
    }

    #[allow(clippy::unnecessary_wraps)] // `None` on systems without Unix accounts
    pub fn current_uid() -> Option<u32> {
        Some(nix::unistd::geteuid().as_raw())
    }

    fn enumerate(database: &str, file: &str) -> Vec<Account> {
        let from_getent = std::process::Command::new("getent")
            .arg(database)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| parse_account_lines(&String::from_utf8_lossy(&output.stdout)))
            .filter(|accounts| !accounts.is_empty());
        let accounts = from_getent.unwrap_or_else(|| {
            std::fs::read_to_string(file)
                .map(|text| parse_account_lines(&text))
                .unwrap_or_default()
        });
        sorted_unique(accounts)
    }

    pub fn users() -> Vec<Account> {
        enumerate("passwd", "/etc/passwd")
    }

    pub fn groups() -> Vec<Account> {
        enumerate("group", "/etc/group")
    }

    fn privileged() -> bool {
        nix::unistd::geteuid().is_root()
            || std::fs::read_to_string("/proc/self/status")
                .is_ok_and(|status| status_has_cap_chown(&status))
    }

    pub fn can_change_owner() -> Result<(), Denial> {
        if privileged() {
            Ok(())
        } else {
            Err(Denial::new(
                DenialCode::NotPermitted,
                gettext(OWNER_NEEDS_PRIVILEGES),
            ))
        }
    }

    pub fn can_change_group(file_owner: Option<u32>) -> Result<(), Denial> {
        if privileged() || file_owner == current_uid() {
            Ok(())
        } else {
            Err(Denial::new(
                DenialCode::NotPermitted,
                gettext(GROUP_NEEDS_OWNER),
            ))
        }
    }

    #[allow(clippy::unnecessary_wraps)] // a denial on systems without Unix accounts
    pub fn assignable_groups() -> Result<AssignableGroups, Denial> {
        if privileged() {
            return Ok(AssignableGroups {
                groups: groups(),
                limited: None,
            });
        }
        let mut ids: Vec<Gid> = nix::unistd::getgroups().unwrap_or_default();
        ids.push(nix::unistd::getegid());
        let groups = ids
            .into_iter()
            .map(|gid| Account {
                id: gid.as_raw(),
                name: group_name(gid.as_raw()).unwrap_or_default(),
            })
            .collect();
        Ok(AssignableGroups {
            groups: sorted_unique(groups),
            limited: Some(gettext(GROUPS_LIMITED)),
        })
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{Account, AssignableGroups, Denial, DenialCode, UNSUPPORTED};
    use crate::i18n::gettext;

    pub fn user_name(_uid: u32) -> Option<String> {
        None
    }

    pub fn group_name(_gid: u32) -> Option<String> {
        None
    }

    pub fn user_id(_name: &str) -> Option<u32> {
        None
    }

    pub fn group_id(_name: &str) -> Option<u32> {
        None
    }

    pub fn current_uid() -> Option<u32> {
        None
    }

    pub fn users() -> Vec<Account> {
        Vec::new()
    }

    pub fn groups() -> Vec<Account> {
        Vec::new()
    }

    pub fn can_change_owner() -> Result<(), Denial> {
        Err(Denial::new(DenialCode::Unsupported, gettext(UNSUPPORTED)))
    }

    pub fn can_change_group(_file_owner: Option<u32>) -> Result<(), Denial> {
        Err(Denial::new(DenialCode::Unsupported, gettext(UNSUPPORTED)))
    }

    pub fn assignable_groups() -> Result<AssignableGroups, Denial> {
        Err(Denial::new(DenialCode::Unsupported, gettext(UNSUPPORTED)))
    }
}

/// The name of user `uid`, `None` when unknown.
pub fn user_name(uid: u32) -> Option<String> {
    imp::user_name(uid)
}

/// The name of group `gid`, `None` when unknown.
pub fn group_name(gid: u32) -> Option<String> {
    imp::group_name(gid)
}

/// The user called `name`, or a numeric id as typed ("1000").
pub fn user_id(name: &str) -> Option<u32> {
    imp::user_id(name)
}

/// The group called `name`, or a numeric id as typed.
pub fn group_id(name: &str) -> Option<u32> {
    imp::group_id(name)
}

/// User `uid` with its name (empty when unknown).
pub fn user(uid: u32) -> Account {
    Account {
        id: uid,
        name: user_name(uid).unwrap_or_default(),
    }
}

/// Group `gid` with its name (empty when unknown).
pub fn group(gid: u32) -> Account {
    Account {
        id: gid,
        name: group_name(gid).unwrap_or_default(),
    }
}

/// The effective user of this process.
pub fn current_user() -> Option<Account> {
    imp::current_uid().map(user)
}

/// Every user (sorted by name), for an owner editor; empty when unsupported.
pub fn users() -> Vec<Account> {
    imp::users()
}

/// Every group (sorted by name); empty when unsupported.
pub fn groups() -> Vec<Account> {
    imp::groups()
}

/// Whether this process may give entries another owner (root or `CAP_CHOWN`); the
/// denial ([`DenialCode::NotPermitted`]) says why not.
pub fn can_change_owner() -> Result<(), Denial> {
    imp::can_change_owner()
}

/// Whether this process may change the group of an entry owned by `file_owner`:
/// privileged, or the owner itself (and then only to its own groups,
/// [`assignable_groups`]).
pub fn can_change_group(file_owner: Option<u32>) -> Result<(), Denial> {
    imp::can_change_group(file_owner)
}

/// The groups this process may assign: all of them when privileged, otherwise the
/// user's own (supplementary and effective) groups, with
/// [`AssignableGroups::limited`] saying so.
pub fn assignable_groups() -> Result<AssignableGroups, Denial> {
    imp::assignable_groups()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_passwd_and_group_lines() {
        let text = "root:x:0:0:root:/root:/bin/bash\n# comment\nbroken\n\
                    me:x:1000:1000::/home/me:/bin/sh\n+nis::::\nwheel:x:10:me,root\nbad:x:abc:\n";
        assert_eq!(
            parse_account_lines(text),
            vec![
                Account {
                    id: 0,
                    name: "root".into()
                },
                Account {
                    id: 1000,
                    name: "me".into()
                },
                Account {
                    id: 10,
                    name: "wheel".into()
                },
            ]
        );
        assert_eq!(user(4_000_000_000).label(), "4000000000");
        assert_eq!(
            Account {
                id: 5,
                name: "x".into()
            }
            .label(),
            "x (5)"
        );
    }

    #[test]
    fn reads_cap_chown_from_status() {
        assert!(status_has_cap_chown(
            "Name:\tx\nCapEff:\t000001ffffffffff\n"
        ));
        assert!(!status_has_cap_chown("CapEff:\t0000000000000000\n"));
        assert!(!status_has_cap_chown("CapEff:\t0000000000000002\n"));
        assert!(!status_has_cap_chown("Name:\tx\n"));
    }

    #[cfg(unix)]
    #[test]
    fn resolves_the_current_user_and_root() {
        let me = current_user().unwrap();
        assert_eq!(user_id(&me.id.to_string()), Some(me.id));
        if !me.name.is_empty() {
            assert_eq!(user_id(&me.name), Some(me.id));
        }
        assert_eq!(user_name(0).as_deref(), Some("root"));
        assert_eq!(group_id("0"), Some(0));
        assert_eq!(user_id("no-such-user-lcmd"), None);
        assert_eq!(user_id("4294967295"), None);
        assert!(users().iter().any(|account| account.id == 0));
        assert!(groups().iter().any(|account| account.id == 0));
    }

    #[cfg(unix)]
    #[test]
    fn owner_changes_need_privileges() {
        let privileged = nix::unistd::geteuid().is_root()
            || std::fs::read_to_string("/proc/self/status")
                .is_ok_and(|status| status_has_cap_chown(&status));
        let groups = assignable_groups().unwrap();
        let own_gid = nix::unistd::getegid().as_raw();
        assert!(groups.groups.iter().any(|group| group.id == own_gid));
        if privileged {
            assert_eq!(can_change_owner(), Ok(()));
            assert_eq!(groups.limited, None);
        } else {
            let denial = can_change_owner().unwrap_err();
            assert_eq!(denial.code, DenialCode::NotPermitted);
            assert_eq!(denial.reason, "Only an administrator can change the owner");
            assert_eq!(
                groups.limited.as_deref(),
                Some("Only groups you belong to can be assigned")
            );
            let me = current_user().map(|account| account.id);
            assert_eq!(can_change_group(me), Ok(()));
            assert_eq!(
                can_change_group(Some(0)).unwrap_err().code,
                DenialCode::NotPermitted
            );
        }
    }
}
