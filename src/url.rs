//! Minimal YouTube link parsing. No network, no cookies, no accounts.

/// Turn any common YouTube link (or a bare 11-char id) into a canonical watch URL.
pub fn canonical(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if is_id(s) {
        return Some(watch_url(s));
    }

    let lower = s.to_ascii_lowercase();
    if !(lower.contains("youtube.com") || lower.contains("youtu.be")) {
        return None;
    }

    // Order matters: "v=" also appears inside youtu.be links, so check the
    // path-style prefixes first.
    for key in ["youtu.be/", "/shorts/", "/embed/", "/live/", "/v/", "v="] {
        if let Some(pos) = lower.find(key) {
            let rest = &s[pos + key.len()..];
            let id: String = rest.chars().take(11).collect();
            if is_id(&id) {
                return Some(watch_url(&id));
            }
        }
    }
    None
}

fn is_id(s: &str) -> bool {
    s.len() == 11
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

#[cfg(test)]
mod tests {
    use super::canonical;

    #[test]
    fn parses_common_forms() {
        for input in [
            "dQw4w9WgXcQ",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ?t=42",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ&list=x",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
        ] {
            assert_eq!(
                canonical(input).as_deref(),
                Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
                "{input}"
            );
        }
        assert_eq!(canonical("https://example.com"), None);
        assert_eq!(canonical(""), None);
        assert_eq!(canonical("https://youtube.com/watch?v=short"), None);
    }
}
