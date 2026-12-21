//! Per-user permissions that inherit down the directory tree.

use crate::paths;
use serde::Deserialize;
use std::{collections::BTreeMap, fmt};

/// A set of rights on a directory and everything below it.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RightsSpec")]
pub struct Rights(u8);

impl Rights {
    pub const NONE: Rights = Rights(0);
    /// See directory contents.
    pub const LIST: Rights = Rights(1);
    /// Download files.
    pub const READ: Rights = Rights(2);
    /// Upload, replace and append to files, and create directories.
    pub const WRITE: Rights = Rights(4);
    /// Delete files and empty directories, and move things away.
    pub const DELETE: Rights = Rights(8);

    pub const fn with(self, other: Rights) -> Rights {
        Rights(self.0 | other.0)
    }

    pub fn has(self, other: Rights) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn is_none(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Debug for Rights {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = [
            (Rights::LIST, "list"),
            (Rights::READ, "read"),
            (Rights::WRITE, "write"),
            (Rights::DELETE, "delete"),
        ]
        .into_iter()
        .filter_map(|(right, name)| self.has(right).then_some(name))
        .collect();
        write!(f, "[{}]", names.join(", "))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RightsSpec {
    Preset(String),
    List(Vec<String>),
}

impl TryFrom<RightsSpec> for Rights {
    type Error = String;

    fn try_from(spec: RightsSpec) -> Result<Self, String> {
        match spec {
            RightsSpec::Preset(name) => match name.as_str() {
                "none" => Ok(Rights::NONE),
                "read_only" => Ok(Rights::LIST.with(Rights::READ)),
                "full" => Ok(Rights::LIST
                    .with(Rights::READ)
                    .with(Rights::WRITE)
                    .with(Rights::DELETE)),
                other => Err(format!(
                    "unknown access level '{other}': use none, read_only, full, or a list such as [list, write]"
                )),
            },
            RightsSpec::List(names) => names.iter().try_fold(Rights::NONE, |rights, name| {
                Ok(rights.with(match name.as_str() {
                    "list" => Rights::LIST,
                    "read" => Rights::READ,
                    "write" => Rights::WRITE,
                    "delete" => Rights::DELETE,
                    other => {
                        return Err(format!(
                            "unknown right '{other}': use list, read, write or delete"
                        ));
                    }
                }))
            }),
        }
    }
}

/// A user's rights over their home. Paths are normalized and relative to that home.
#[derive(Clone, Debug)]
pub struct AccessMap {
    base: Rights,
    rules: BTreeMap<String, Rights>,
}

impl AccessMap {
    pub fn new(base: Rights, rules: BTreeMap<String, Rights>) -> Self {
        AccessMap { base, rules }
    }

    /// The rights at `path`: the rule on the nearest enclosing directory, replacing (not adding
    /// to) whatever was set further up.
    pub fn at(&self, path: &str) -> Rights {
        let mut current = path;
        loop {
            if let Some(rights) = self.rules.get(current) {
                return *rights;
            }
            match paths::parent(current) {
                Some(parent) => current = parent,
                None => return self.base,
            }
        }
    }

    /// Whether `path` must be passable because a rule further down grants something.
    pub fn leads_to_grant(&self, path: &str) -> bool {
        self.rules
            .iter()
            .any(|(rule, rights)| !rights.is_none() && rule != path && paths::is_within(rule, path))
    }

    /// Whether the user may know that `path` exists.
    pub fn visible(&self, path: &str) -> bool {
        !self.at(path).is_none() || self.leads_to_grant(path)
    }

    /// Directories named in rules that the user can reach.
    pub fn granted_dirs(&self) -> impl Iterator<Item = &str> {
        self.rules
            .iter()
            .filter(|(_, rights)| !rights.is_none())
            .map(|(path, _)| path.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rights(yaml: &str) -> Rights {
        serde_saphyr::from_str(yaml).unwrap()
    }

    fn map(base: &str, rules: &[(&str, &str)]) -> AccessMap {
        AccessMap::new(
            rights(base),
            rules
                .iter()
                .map(|(path, spec)| (path.to_string(), rights(spec)))
                .collect(),
        )
    }

    #[test]
    fn nearest_rule_wins_and_is_inherited() {
        let access = map(
            "read_only",
            &[
                ("inbox", "[list, write]"),
                ("inbox/archive", "none"),
                ("inbox/archive/2026", "full"),
            ],
        );
        assert_eq!(access.at(""), rights("read_only"));
        assert_eq!(access.at("other/deep/file"), rights("read_only"));
        assert_eq!(access.at("inbox/a/b"), rights("[list, write]"));
        assert_eq!(access.at("inbox/archive/x"), Rights::NONE);
        assert_eq!(access.at("inbox/archive/2026/x"), rights("full"));
        // A sibling that merely shares the prefix does not inherit the rule.
        assert_eq!(access.at("inbox2"), rights("read_only"));
    }

    #[test]
    fn denied_directory_is_visible_only_on_the_way_to_a_grant() {
        let access = map(
            "none",
            &[("a/b", "read_only"), ("secret", "none"), ("a/c", "none")],
        );
        assert!(access.visible(""));
        assert!(access.visible("a"));
        assert!(access.visible("a/b/file"));
        assert!(!access.visible("a/c"));
        assert!(!access.visible("secret"));
        assert!(!access.visible("a/file"));
    }

    #[test]
    fn rejects_unknown_names() {
        assert!(serde_saphyr::from_str::<Rights>("admin").is_err());
        assert!(serde_saphyr::from_str::<Rights>("[list, execute]").is_err());
        assert_eq!(rights("[]"), Rights::NONE);
    }
}
