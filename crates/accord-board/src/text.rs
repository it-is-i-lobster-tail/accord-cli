//! Small string helpers shared by the judgments and the views.

/// The first 12 characters of a commit.
pub(crate) fn short(commit: &str) -> &str {
    match commit.char_indices().nth(12) {
        Some((i, _)) => &commit[..i],
        None => commit,
    }
}

/// `"(none)"` for an empty string.
pub(crate) fn or_none(s: &str) -> &str {
    if s.is_empty() { "(none)" } else { s }
}

/// `": s"`, or nothing for an empty string.
pub(crate) fn colon(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        format!(": {s}")
    }
}

/// Upper-cases the first character.
pub(crate) fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Shortens `s` (trimmed) to at most `n` characters, ending in `…` when cut.
pub(crate) fn truncate(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        return s.to_owned();
    }
    let cut: String = s.chars().take(n.saturating_sub(1)).collect();
    format!("{}…", cut.trim())
}

/// Go's `%q` for plain strings.
pub(crate) fn q(s: &str) -> String {
    format!("{s:?}")
}

/// Go's `t.UTC().Format(time.RFC3339)` from accord-core's RFC 3339 rendering
/// (which keeps fractional seconds): drops the fraction.
pub(crate) fn whole_seconds(rfc3339: String) -> String {
    match (rfc3339.find('.'), rfc3339.rfind('Z')) {
        (Some(dot), Some(z)) if dot < z => format!("{}{}", &rfc3339[..dot], &rfc3339[z..]),
        _ => rfc3339,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(short("0123456789abcdef"), "0123456789ab");
        assert_eq!(short("abc"), "abc");
        assert_eq!(or_none(""), "(none)");
        assert_eq!(colon(""), "");
        assert_eq!(colon("x"), ": x");
        assert_eq!(capitalize("task x"), "Task x");
        assert_eq!(capitalize(""), "");
        assert_eq!(truncate("  short  ", 10), "short");
        assert_eq!(truncate("abcdef ghij", 8), "abcdef…");
        assert_eq!(truncate("äöüäöü", 4), "äöü…");
        assert_eq!(q("a \"b\""), "\"a \\\"b\\\"\"");
        assert_eq!(
            whole_seconds("2026-01-02T03:04:05.5Z".into()),
            "2026-01-02T03:04:05Z"
        );
        assert_eq!(
            whole_seconds("2026-01-02T03:04:05Z".into()),
            "2026-01-02T03:04:05Z"
        );
    }
}
