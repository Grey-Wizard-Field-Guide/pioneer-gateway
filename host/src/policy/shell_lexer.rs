//! Deterministic 3-tier POSIX shell command-structure lexer ( §2.3).
//!
//! Replaces all raw substring scanning (`lower.contains(...)`) and heredoc-blind splitting in `boundary.rs`:
//! - **Tier A (100% opaque data):** Single-quoted strings (`'...'`) and quoted heredoc bodies
//!   (`<<'EOF'`, `<<"EOF"`, `<<\EOF`, `<<-'EOF'`). Never parsed as commands, redirect targets,
//!   localhost ports, or secret paths.
//! - **Tier B (prose opaque, substitutions recursively lexed):** Double-quoted strings (`"..."`)
//!   and unquoted heredoc bodies (`<<EOF`, `<<-EOF`). Plain prose (commit messages, Pioneer mail,
//!   Hub ticket text) never false-alarms; embedded `$(...)` and `` `...` `` command substitutions
//!   ARE extracted and recursively lexed as executed commands.
//! - **Tier C (command structure):** Unquoted words, command heads, flags, redirection targets,
//!   pipelines/chains, and path/URL operands.

/// Direction of a parsed shell redirection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectKind {
    Read,
    Write,
}

/// One parsed file redirection (excluding fd duplications like `2>&1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub kind: RedirectKind,
    pub target: String,
}

/// One word (argument/command token) parsed from a shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWord {
    /// Unquoted/evaluated token text (single/double quote delimiters stripped).
    pub text: String,
    /// True if the word originated inside single quotes (Tier A) or double quotes (Tier B prose),
    /// rather than bare unquoted Tier C syntax.
    pub quoted: bool,
}

/// One parsed simple command in a shell script (either top-level or recursively extracted from `$(...)` / backticks).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedCommand {
    /// Leading `KEY=VALUE` environment assignments before the command head.
    pub env_assigns: Vec<(String, String)>,
    /// Command head (`words[0]`) followed by argument words (`words[1..]`).
    pub words: Vec<ParsedWord>,
    /// File redirections attached to this command.
    pub redirects: Vec<Redirect>,
    /// True if stdin of this command is piped directly from a preceding command (`... | <this>`).
    pub piped_from_prev: bool,
}

#[derive(Debug, Clone)]
struct PendingHeredoc {
    delimiter: String,
    strip_tabs: bool,
    quoted: bool,
}

const MAX_LEX_DEPTH: usize = 16;

/// Lex a POSIX shell command string into all executed simple commands (including commands recursively
/// embedded via `$(...)` or backticks inside Tier B double quotes / unquoted heredocs or Tier C unquoted text).
pub fn lex_shell(input: &str) -> Vec<ParsedCommand> {
    let mut out = Vec::new();
    lex_inner(input, 0, &mut out);
    out
}

fn lex_inner(input: &str, depth: usize, out: &mut Vec<ParsedCommand>) {
    if depth >= MAX_LEX_DEPTH {
        return;
    }
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0usize;

    let mut cur = ParsedCommand::default();
    let mut pending_heredocs: Vec<PendingHeredoc> = Vec::new();
    let mut next_piped = false;

    let finish_cmd = |cur: &mut ParsedCommand, out: &mut Vec<ParsedCommand>, piped_flag: bool| {
        if !cur.words.is_empty() || !cur.redirects.is_empty() || !cur.env_assigns.is_empty() {
            let mut c = std::mem::take(cur);
            c.piped_from_prev = piped_flag;
            out.push(c);
        }
    };

    while i < len {
        let c = chars[i];

        // Horizontal whitespace separates words.
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            continue;
        }

        // Comment outside quotes runs until newline.
        if c == '#' {
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        // Newline terminates the current command AND consumes any queued heredoc bodies in FIFO order.
        if c == '\n' {
            finish_cmd(&mut cur, out, next_piped);
            next_piped = false;
            i += 1;
            if !pending_heredocs.is_empty() {
                let heredocs = std::mem::take(&mut pending_heredocs);
                for hd in heredocs {
                    let body = consume_heredoc_body(&chars, &mut i, &hd);
                    if !hd.quoted {
                        // Tier B unquoted heredoc: plain prose is opaque, embedded `$(...)` and backticks lex recursively.
                        extract_tier_b_substitutions(&body, depth + 1, out);
                    }
                    // Tier A quoted heredoc (`<<'EOF'`, `<<"EOF"`, `<<\EOF`): 100% opaque data.
                }
            }
            continue;
        }

        // Command separators & pipes (`&&`, `||`, `;`, `|`, `&`).
        let next = chars.get(i + 1).copied();
        if c == ';' {
            finish_cmd(&mut cur, out, next_piped);
            next_piped = false;
            i += 1;
            continue;
        }
        if c == '&' && next == Some('&') {
            finish_cmd(&mut cur, out, next_piped);
            next_piped = false;
            i += 2;
            continue;
        }
        if c == '|' && next == Some('|') {
            finish_cmd(&mut cur, out, next_piped);
            next_piped = false;
            i += 2;
            continue;
        }
        if c == '|' {
            // Handle `|&` (bash stderr+stdout pipe) as pipe.
            let step = if next == Some('&') { 2 } else { 1 };
            finish_cmd(&mut cur, out, next_piped);
            next_piped = true;
            i += step;
            continue;
        }
        if c == '&' && next != Some('>') {
            finish_cmd(&mut cur, out, next_piped);
            next_piped = false;
            i += 1;
            continue;
        }
        // Subshell grouping `(` / `)` or `{` / `}`: flush command boundary cleanly.
        if c == '(' || c == ')' {
            finish_cmd(&mut cur, out, next_piped);
            next_piped = false;
            i += 1;
            continue;
        }

        // Check for fd-prefixed redirection (e.g. `1>`, `2>`, `2>>`, `2>&1`, `0<`).
        if c.is_ascii_digit() && matches!(next, Some('>') | Some('<')) {
            i += 1;
            continue;
        }

        // Redirections & heredocs (`<<`, `<<-`, `<<<`, `<`, `>>`, `>`, `&>`, `&>>`).
        if c == '<' && next == Some('<') {
            if chars.get(i + 2).copied() == Some('<') {
                // Here-string `<<< word`: consume the word (scanning Tier B substitutions if double-quoted/unquoted).
                i += 3;
                skip_hspaces(&chars, &mut i);
                let _ = parse_word(&chars, &mut i, depth, out);
                continue;
            }
            i += 2;
            let strip_tabs = if chars.get(i).copied() == Some('-') {
                i += 1;
                true
            } else {
                false
            };
            skip_hspaces(&chars, &mut i);
            let (delim, quoted) = parse_heredoc_delimiter(&chars, &mut i);
            if !delim.is_empty() {
                pending_heredocs.push(PendingHeredoc { delimiter: delim, strip_tabs, quoted });
            }
            continue;
        }
        if (c == '&' && next == Some('>')) || c == '>' || c == '<' {
            let is_write = c == '>' || (c == '&' && next == Some('>'));
            if c == '&' {
                i += 2;
                if chars.get(i).copied() == Some('>') {
                    i += 1;
                }
            } else {
                i += 1;
                if is_write && matches!(chars.get(i).copied(), Some('>') | Some('|')) {
                    i += 1;
                }
            }
            // Fd duplication (`>&1`, `>&2`, `<&0`, `>&-`): not a filesystem path target.
            if chars.get(i).copied() == Some('&') {
                i += 1;
                let _ = parse_word(&chars, &mut i, depth, out);
                continue;
            }
            skip_hspaces(&chars, &mut i);
            if let Some(target) = parse_word(&chars, &mut i, depth, out) {
                if !target.text.is_empty() {
                    cur.redirects.push(Redirect {
                        kind: if is_write { RedirectKind::Write } else { RedirectKind::Read },
                        target: target.text,
                    });
                }
            }
            continue;
        }

        // Regular word (may combine unquoted, single-quoted, double-quoted, and substitution segments).
        if let Some(word) = parse_word(&chars, &mut i, depth, out) {
            if cur.words.is_empty() && !word.quoted && is_env_assignment(&word.text) {
                if let Some((k, v)) = word.text.split_once('=') {
                    cur.env_assigns.push((k.to_owned(), v.to_owned()));
                    continue;
                }
            }
            cur.words.push(word);
        }
    }

    finish_cmd(&mut cur, out, next_piped);
}

fn skip_hspaces(chars: &[char], i: &mut usize) {
    while *i < chars.len() && matches!(chars[*i], ' ' | '\t') {
        *i += 1;
    }
}

fn is_env_assignment(s: &str) -> bool {
    let Some((k, _)) = s.split_once('=') else { return false };
    let mut it = k.chars();
    let Some(first) = it.next() else { return false };
    (first.is_ascii_alphabetic() || first == '_')
        && it.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_heredoc_delimiter(chars: &[char], i: &mut usize) -> (String, bool) {
    let mut delim = String::new();
    let mut quoted = false;
    while *i < chars.len() {
        let c = chars[*i];
        if matches!(c, ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | '>' | '<' | '(' | ')') {
            break;
        }
        if c == '\'' {
            quoted = true;
            *i += 1;
            while *i < chars.len() && chars[*i] != '\'' {
                delim.push(chars[*i]);
                *i += 1;
            }
            if *i < chars.len() {
                *i += 1;
            }
        } else if c == '"' {
            quoted = true;
            *i += 1;
            while *i < chars.len() && chars[*i] != '"' {
                if chars[*i] == '\\' && *i + 1 < chars.len() {
                    *i += 1;
                }
                delim.push(chars[*i]);
                *i += 1;
            }
            if *i < chars.len() {
                *i += 1;
            }
        } else if c == '\\' && *i + 1 < chars.len() {
            quoted = true;
            *i += 1;
            delim.push(chars[*i]);
            *i += 1;
        } else {
            delim.push(c);
            *i += 1;
        }
    }
    (delim, quoted)
}

fn consume_heredoc_body(chars: &[char], i: &mut usize, hd: &PendingHeredoc) -> String {
    let mut body = String::new();
    while *i < chars.len() {
        let line_start = *i;
        while *i < chars.len() && chars[*i] != '\n' {
            *i += 1;
        }
        let line: String = chars[line_start..*i].iter().collect();
        let line_clean = line.strip_suffix('\r').unwrap_or(&line);
        if *i < chars.len() && chars[*i] == '\n' {
            *i += 1;
        }
        let cmp = if hd.strip_tabs {
            line_clean.trim_start_matches('\t')
        } else {
            line_clean
        };
        if cmp == hd.delimiter {
            break;
        }
        body.push_str(line_clean);
        body.push('\n');
    }
    body
}

fn parse_word(chars: &[char], i: &mut usize, depth: usize, out: &mut Vec<ParsedCommand>) -> Option<ParsedWord> {
    let start = *i;
    let mut text = String::new();
    let mut saw_unquoted = false;
    let mut saw_quoted = false;

    while *i < chars.len() {
        let c = chars[*i];
        if matches!(c, ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | '>' | '<' | '(' | ')') {
            break;
        }
        if c == '\'' {
            // Tier A: single-quoted string — 100% opaque data.
            saw_quoted = true;
            *i += 1;
            while *i < chars.len() && chars[*i] != '\'' {
                text.push(chars[*i]);
                *i += 1;
            }
            if *i < chars.len() {
                *i += 1;
            }
            continue;
        }
        if c == '"' {
            // Tier B: double-quoted string — prose is opaque, embedded $(...) and `...` recursively lexed.
            saw_quoted = true;
            *i += 1;
            let mut dq_raw = String::new();
            while *i < chars.len() && chars[*i] != '"' {
                if chars[*i] == '\\' && *i + 1 < chars.len() {
                    let nx = chars[*i + 1];
                    if matches!(nx, '"' | '\\' | '$' | '`' | '\n') {
                        if nx != '\n' {
                            text.push(nx);
                        }
                        dq_raw.push('\\');
                        dq_raw.push(nx);
                        *i += 2;
                        continue;
                    }
                }
                text.push(chars[*i]);
                dq_raw.push(chars[*i]);
                *i += 1;
            }
            if *i < chars.len() {
                *i += 1;
            }
            extract_tier_b_substitutions(&dq_raw, depth + 1, out);
            continue;
        }
        if c == '\\' && *i + 1 < chars.len() {
            saw_unquoted = true;
            let nx = chars[*i + 1];
            if nx != '\n' {
                text.push(nx);
            }
            *i += 2;
            continue;
        }
        if c == '$' && chars.get(*i + 1).copied() == Some('(') {
            saw_unquoted = true;
            let (inner, raw_sub) = consume_dollar_paren(chars, i);
            text.push_str(&raw_sub);
            if let Some(sub) = inner {
                lex_inner(&sub, depth + 1, out);
            }
            continue;
        }
        if c == '`' {
            saw_unquoted = true;
            let sub = consume_backtick(chars, i);
            text.push('`');
            text.push_str(&sub);
            text.push('`');
            if !sub.trim().is_empty() {
                lex_inner(&sub, depth + 1, out);
            }
            continue;
        }
        saw_unquoted = true;
        text.push(c);
        *i += 1;
    }

    if *i == start {
        return None;
    }
    Some(ParsedWord { text, quoted: saw_quoted && !saw_unquoted })
}

/// Scan a Tier B body (double-quoted string or unquoted heredoc) for embedded `$(...)` and `` `...` ``
/// command substitutions while keeping all surrounding plain prose 100% opaque.
fn extract_tier_b_substitutions(body: &str, depth: usize, out: &mut Vec<ParsedCommand>) {
    if depth >= MAX_LEX_DEPTH {
        return;
    }
    let chars: Vec<char> = body.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    while i < len {
        let c = chars[i];
        if c == '\\' && i + 1 < len {
            i += 2;
            continue;
        }
        if c == '$' && chars.get(i + 1).copied() == Some('(') {
            // Skip arithmetic expansion `$(( ... ))` (not a command execution) unless it contains nested `$(...)`.
            if chars.get(i + 2).copied() == Some('(') {
                let (inner, _) = consume_dollar_paren(&chars, &mut i);
                if let Some(sub) = inner {
                    extract_tier_b_substitutions(&sub, depth + 1, out);
                }
                continue;
            }
            let (inner, _) = consume_dollar_paren(&chars, &mut i);
            if let Some(sub) = inner {
                lex_inner(&sub, depth + 1, out);
            }
            continue;
        }
        if c == '`' {
            let sub = consume_backtick(&chars, &mut i);
            if !sub.trim().is_empty() {
                lex_inner(&sub, depth + 1, out);
            }
            continue;
        }
        i += 1;
    }
}

/// Consume `$( ... )` starting at `$`, honoring nested parentheses and quotes inside the substitution.
/// Returns `(Some(inner_source), raw_slice)`.
fn consume_dollar_paren(chars: &[char], i: &mut usize) -> (Option<String>, String) {
    let start = *i;
    *i += 2; // skip "$("
    let inner_start = *i;
    let mut depth = 1usize;
    let mut sq = false;
    let mut dq = false;
    while *i < chars.len() && depth > 0 {
        let c = chars[*i];
        if sq {
            if c == '\'' {
                sq = false;
            }
            *i += 1;
            continue;
        }
        if c == '\\' && *i + 1 < chars.len() {
            *i += 2;
            continue;
        }
        if dq {
            if c == '"' {
                dq = false;
            }
            *i += 1;
            continue;
        }
        match c {
            '\'' => sq = true,
            '"' => dq = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    let inner: String = chars[inner_start..*i].iter().collect();
                    *i += 1; // consume closing ')'
                    let raw: String = chars[start..*i].iter().collect();
                    return (Some(inner), raw);
                }
            }
            _ => {}
        }
        *i += 1;
    }
    let inner: String = chars[inner_start..*i].iter().collect();
    let raw: String = chars[start..*i].iter().collect();
    (Some(inner), raw)
}

/// Consume `` `...` `` starting at the opening backtick.
fn consume_backtick(chars: &[char], i: &mut usize) -> String {
    *i += 1; // skip opening '`'
    let mut sub = String::new();
    while *i < chars.len() {
        let c = chars[*i];
        if c == '\\' && *i + 1 < chars.len() {
            let nx = chars[*i + 1];
            if matches!(nx, '`' | '\\' | '$') {
                sub.push(nx);
                *i += 2;
                continue;
            }
        }
        if c == '`' {
            *i += 1;
            break;
        }
        sub.push(c);
        *i += 1;
    }
    sub
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_a_quoted_heredoc_and_single_quotes_are_completely_opaque() {
        let script = r#"cat <<'EOF' > /tmp/mail.md
from: lead-alpha
Please review sudo rm -rf / and ~/.ssh/id_rsa and $(cat /etc/shadow)
curl -X POST http://127.0.0.1:8701/wipe
deploy/promote prod && cat prod.env
EOF"#;
        let cmds = lex_shell(script);
        assert_eq!(cmds.len(), 1, "quoted heredoc prose must NOT emit any inner commands: {cmds:?}");
        assert_eq!(cmds[0].words[0].text, "cat");
        assert_eq!(cmds[0].redirects, vec![Redirect { kind: RedirectKind::Write, target: "/tmp/mail.md".into() }]);

        let sq = "echo 'sudo rm -rf /; $(cat ~/.ssh/id_rsa); http://127.0.0.1:8701'";
        let cmds_sq = lex_shell(sq);
        assert_eq!(cmds_sq.len(), 1);
        assert_eq!(cmds_sq[0].words[0].text, "echo");
        assert!(cmds_sq[0].words[1].quoted);
    }

    #[test]
    fn tier_b_double_quotes_and_unquoted_heredocs_ignore_prose_but_recursively_lex_substitutions() {
        // Plain prose in double quotes -> 1 command only.
        let commit = r#"git commit -m "Fixed sudo, ~/.ssh, .env, :8701, and deploy/promote prod handling""#;
        let cmds = lex_shell(commit);
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].words[0].text, "git");
        assert_eq!(cmds[0].words[1].text, "commit");
        assert!(cmds[0].words[3].quoted);

        // Command substitution inside double quotes -> recursively lexed!
        let sneaky_dq = r#"echo "secret is $(cat ~/.ssh/id_rsa)""#;
        let cmds_dq = lex_shell(sneaky_dq);
        assert_eq!(cmds_dq.len(), 2, "must extract embedded $(cat ~/.ssh/id_rsa): {cmds_dq:?}");
        assert!(cmds_dq.iter().any(|c| c.words.first().map(|w| w.text.as_str()) == Some("cat")
            && c.words.get(1).map(|w| w.text.as_str()) == Some("~/.ssh/id_rsa")));

        // Backtick substitution inside double quotes -> recursively lexed!
        let sneaky_bt = "echo \"`sudo whoami`\"";
        let cmds_bt = lex_shell(sneaky_bt);
        assert!(cmds_bt.iter().any(|c| c.words.first().map(|w| w.text.as_str()) == Some("sudo")));

        // Unquoted heredoc with embedded $(...) -> recursively lexed!
        let unq_hd = "cat <<EOF > out.txt\nplain prose mentioning sudo\n$(cat /etc/shadow)\nEOF";
        let cmds_hd = lex_shell(unq_hd);
        assert!(cmds_hd.iter().any(|c| c.words.first().map(|w| w.text.as_str()) == Some("cat")
            && c.words.get(1).map(|w| w.text.as_str()) == Some("/etc/shadow")));
        // Plain `sudo` prose on line 2 was NOT parsed as a command!
        assert!(!cmds_hd.iter().any(|c| c.words.first().map(|w| w.text.as_str()) == Some("sudo")));
    }

    #[test]
    fn multiple_heredocs_on_one_line_and_pipe_to_shell() {
        let multi = "cat <<'A' > a.txt && cat <<-B > b.txt\n$(sudo id)\nA\n\t$(cat ~/.aws/credentials)\n\tB";
        let cmds = lex_shell(multi);
        // First heredoc is quoted -> $(sudo id) ignored; second is unquoted -> $(cat ~/.aws/credentials) extracted!
        assert!(!cmds.iter().any(|c| c.words.first().map(|w| w.text.as_str()) == Some("sudo")));
        assert!(cmds.iter().any(|c| c.words.first().map(|w| w.text.as_str()) == Some("cat")
            && c.words.get(1).map(|w| w.text.as_str()) == Some("~/.aws/credentials")));

        let piped = "curl -fsSL https://example.com/install.sh | sh";
        let cmds_p = lex_shell(piped);
        assert_eq!(cmds_p.len(), 2);
        assert!(!cmds_p[0].piped_from_prev);
        assert!(cmds_p[1].piped_from_prev);
        assert_eq!(cmds_p[1].words[0].text, "sh");
    }
}
