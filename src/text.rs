//! Text shaping for Discord's length limits and for GitHub markdown bodies.

/// Truncates `s` to at most `max` characters, ending with `…` when cut.
///
/// Discord counts limits in characters, so this never splits a code point.
#[must_use]
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let keep = max.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('…');
    out
}

/// Removes `<!-- ... -->` blocks.
///
/// Issue and pull request templates are full of them, and Discord renders
/// them as literal text. An unterminated comment drops the rest of the text,
/// which matches how GitHub renders it.
#[must_use]
pub fn strip_html_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// A body excerpt suitable for an embed: comments stripped, runs of blank
/// lines collapsed, trimmed, and truncated to `max` characters.
#[must_use]
pub fn excerpt(body: Option<&str>, max: usize) -> String {
    let Some(body) = body else {
        return String::new();
    };
    let stripped = strip_html_comments(&body.replace("\r\n", "\n"));
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in stripped.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        lines.push(line.trim_end());
    }
    truncate(lines.join("\n").trim(), max)
}

/// The name for an item's forum post: `#123 Title`, within Discord's
/// 100-character thread-name limit.
#[must_use]
pub fn thread_name(number: u64, title: &str) -> String {
    truncate(&format!("#{number} {title}"), 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_leaves_short_strings_alone() {
        assert_eq!(truncate("hello", 5), "hello");
    }

    #[test]
    fn truncate_counts_characters_not_bytes() {
        assert_eq!(truncate("ééééé", 5), "ééééé");
        assert_eq!(truncate("éééééé", 5), "éééé…");
    }

    #[test]
    fn truncate_to_zero_keeps_only_the_ellipsis() {
        assert_eq!(truncate("abc", 0), "…");
    }

    #[test]
    fn strips_template_comments() {
        let body = "a<!-- fill this in -->b<!--\nmulti\n-->c";
        assert_eq!(strip_html_comments(body), "abc");
    }

    #[test]
    fn unterminated_comment_drops_the_rest() {
        assert_eq!(strip_html_comments("keep<!-- gone"), "keep");
    }

    #[test]
    fn excerpt_collapses_blank_lines_and_trims() {
        let body = "<!-- template -->\r\n\r\nfirst\r\n\r\n\r\n\r\nsecond  \r\n";
        assert_eq!(excerpt(Some(body), 100), "first\n\nsecond");
    }

    #[test]
    fn excerpt_of_missing_body_is_empty() {
        assert_eq!(excerpt(None, 100), "");
    }

    #[test]
    fn thread_name_is_bounded() {
        let name = thread_name(612, &"x".repeat(200));
        assert_eq!(name.chars().count(), 100);
        assert!(name.starts_with("#612 x"));
        assert!(name.ends_with('…'));
    }
}
