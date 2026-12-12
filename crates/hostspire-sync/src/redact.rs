//! Keeps credentials out of everything the crate reports.
//!
//! Remotes with credentials are refused before git runs, so none should ever reach a message. This is
//! the second line of defence for text the crate does not control, such as what git prints.

/// Longest text kept from a command, so a message stays readable and bounded.
const MAX_LEN: usize = 1024;

/// Prefixes of the access tokens of common git hosts.
const TOKEN_PREFIXES: [&str; 8] = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "gldt-"];

/// Names whose value is a secret when written as `name=value`.
const SECRET_NAMES: [&str; 6] = ["password=", "passwd=", "token=", "secret=", "access_token=", "api_key="];

/// Hides credentials in text from git or `gh` and keeps it short.
pub(super) fn redact(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines().map(str::trim_end).filter(|line| !line.is_empty()) {
        if !out.is_empty() {
            out.push_str("; ");
        }
        out.push_str(&redact_line(line));
        if out.len() > MAX_LEN {
            break;
        }
    }
    truncate(&mut out);
    out
}

/// Hides the credentials in an address, keeping the rest so it can be shown.
pub(super) fn redact_url(url: &str) -> String {
    let mut out = mask_userinfo(url);
    truncate(&mut out);
    out
}

fn truncate(text: &mut String) {
    if text.len() > MAX_LEN {
        let mut end = MAX_LEN;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
}

fn redact_line(line: &str) -> String {
    // ASCII lowering keeps every byte offset, so positions found in it are valid in `line`.
    let lower = line.to_ascii_lowercase();
    if let Some(at) = lower.find("authorization:") {
        return format!("{}authorization: ***", &line[..at]);
    }
    mask_tokens(&mask_assignments(&mask_userinfo(line)))
}

/// `scheme://user:password@host/` becomes `scheme://***@host/`.
fn mask_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let authority_end = tail
            .find(|c: char| matches!(c, '/' | '?' | '#' | '\'' | '"' | ')' | '>') || c.is_whitespace())
            .unwrap_or(tail.len());
        match tail[..authority_end].rfind('@') {
            Some(userinfo_end) => {
                out.push_str("***");
                rest = &tail[userinfo_end..];
            }
            None => rest = tail,
        }
    }
    out.push_str(rest);
    out
}

/// `password=hunter2&x=1` becomes `password=***&x=1`.
fn mask_assignments(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some((at, name)) = SECRET_NAMES
        .iter()
        .filter_map(|name| lower[search..].find(name).map(|at| (search + at, *name)))
        .min_by_key(|(at, _)| *at)
    {
        let value_start = at + name.len();
        let value_end = text[value_start..]
            .find(|c: char| c == '&' || c == '\'' || c == '"' || c.is_whitespace())
            .map_or(text.len(), |end| value_start + end);
        out.push_str(&text[copied..value_start]);
        out.push_str("***");
        copied = value_end;
        search = value_end;
    }
    out.push_str(&text[copied..]);
    out
}

/// Replaces a word that starts like a known access token.
fn mask_tokens(text: &str) -> String {
    let is_word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let mut flush = |word: &mut String, out: &mut String| {
        if TOKEN_PREFIXES.iter().any(|prefix| word.starts_with(prefix)) {
            out.push_str("***");
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in text.chars() {
        if is_word(c) {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_in_what_git_prints_are_hidden() {
        for (input, secret) in [
            ("fatal: unable to access 'https://alice:s3cr3t@example.com/x.git/': timed out", "s3cr3t"),
            ("fatal: unable to access 'https://ghp_abcdefghijklmnopqrstuvwxyz0123456789@example.com/x.git'", "ghp_"),
            ("remote: Invalid username or password. url=https://example.com/?password=s3cr3t&x=1", "s3cr3t"),
            ("> Authorization: Basic czNjcjN0", "czNjcjN0"),
            ("failed with token github_pat_11ABCDEFG0abcdefghijkl_mnopqrstuvwxyz", "github_pat_11"),
            ("ssh://deploy:s3cr3t@example.com/x.git and https://bob:s3cr3t@host/y", "s3cr3t"),
        ] {
            let redacted = redact(input);
            assert!(!redacted.contains(secret), "{input:?} became {redacted:?}");
        }
    }

    #[test]
    fn the_rest_of_a_message_is_kept_and_bounded() {
        assert_eq!(
            redact("fatal: unable to access 'https://alice:s3cr3t@example.com/x.git/': Could not resolve host"),
            "fatal: unable to access 'https://***@example.com/x.git/': Could not resolve host"
        );
        assert!(redact(&"x".repeat(100_000)).len() < 2 * MAX_LEN);
    }
}
