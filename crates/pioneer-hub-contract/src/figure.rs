/// Standalone Markdown image with immutable, project-relative content.
pub fn parse(line: &str) -> Option<(&str, &str, &str)> {
    let (alt, rest) = line.trim().strip_prefix("![")?.split_once("](asset:")?;
    let (sha, caption) = rest.strip_suffix("\")")?.split_once(" \"")?;
    (sha.len() == 64
        && sha.bytes().all(|b| b.is_ascii_hexdigit())
        && !alt.trim().is_empty()
        && !caption.trim().is_empty())
    .then_some((sha, alt, caption))
}

pub fn parse_fence_open(trimmed: &str) -> Option<(char, usize, String)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    // Backtick fence info string cannot contain backticks
    if first == '`' && rest.contains('`') {
        return None;
    }
    let lang = rest.split_whitespace().next().unwrap_or("").to_owned();
    Some((first, count, lang))
}

pub fn is_fence_close(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}
