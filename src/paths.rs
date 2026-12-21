//! Turns client-supplied FTP paths into safe object keys.

/// S3 limits object keys to 1024 bytes.
pub const MAX_KEY_BYTES: usize = 1024;
/// The usual limit for one file name on a local file system. Applied to S3 as well, so that
/// files can be moved between the two.
pub const MAX_NAME_BYTES: usize = 255;

/// Resolves `.` and `..` and returns a relative path without leading or trailing slashes.
///
/// The root is the empty string. `..` never climbs above the root, which is what confines a
/// user to their home. Returns `None` for names that cannot be stored or listed safely.
pub fn normalize(path: &str) -> Option<String> {
    // A line break in a name would let one file forge extra entries in a directory listing.
    if path.chars().any(char::is_control) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    Some(parts.join("/"))
}

pub fn join(base: &str, rel: &str) -> String {
    match (base.is_empty(), rel.is_empty()) {
        (true, _) => rel.to_string(),
        (_, true) => base.to_string(),
        _ => format!("{base}/{rel}"),
    }
}

/// The containing directory, or `None` for the root itself.
pub fn parent(path: &str) -> Option<&str> {
    if path.is_empty() {
        return None;
    }
    Some(path.rsplit_once('/').map_or("", |(dir, _)| dir))
}

/// Whether `path` is `dir` or lies somewhere below it.
pub fn is_within(path: &str, dir: &str) -> bool {
    dir.is_empty()
        || path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Matches `*` and `?` wildcards, as used by `NLST *.csv` from older clients.
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if let Some((star_p, star_n)) = star {
            p = star_p + 1;
            n = star_n + 1;
            star = Some((star_p, star_n + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_confines_to_root() {
        for (input, want) in [
            ("/", ""),
            ("", ""),
            ("/a/b/", "a/b"),
            ("a//./b", "a/b"),
            ("/a/../b", "b"),
            ("/../../etc/passwd", "etc/passwd"),
            ("/a/../../../b", "b"),
            ("/..a/b..", "..a/b.."),
        ] {
            assert_eq!(normalize(input).as_deref(), Some(want), "{input}");
        }
        assert_eq!(normalize("/a\r\nb"), None);
        assert_eq!(normalize("/a\0b"), None);
    }

    #[test]
    fn within_respects_path_boundaries() {
        assert!(is_within("a/b", "a"));
        assert!(is_within("a", "a"));
        assert!(is_within("a", ""));
        assert!(!is_within("ab", "a"));
        assert!(!is_within("a", "a/b"));
    }

    #[test]
    fn wildcards() {
        assert!(wildcard_match("*.csv", "a.csv"));
        assert!(wildcard_match("*", ""));
        assert!(wildcard_match("a*b*c", "aXbXbc"));
        assert!(wildcard_match("??.txt", "ab.txt"));
        assert!(!wildcard_match("*.csv", "a.csv.tmp"));
        assert!(!wildcard_match("?.txt", "ab.txt"));
    }
}
