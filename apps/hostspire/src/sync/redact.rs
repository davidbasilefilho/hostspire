//! Keeps credentials and network addresses out of everything the module reports.
//!
//! Remotes with credentials are refused before git runs, so none should reach a message. This is the
//! second line of defence for text the module does not control, such as what git prints: addresses are
//! replaced whole, because the records of hostspire never hold a network address.

/// Longest text kept from a command, so a message stays readable and bounded.
const MAX_LEN: usize = 1024;

/// Prefixes of the access tokens of common git hosts.
const TOKEN_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "gldt-",
];

/// Names whose value is a secret when written as `name=value`.
const SECRET_NAMES: &[&str] = &[
    "password=",
    "passwd=",
    "token=",
    "secret=",
    "access_token=",
    "api_key=",
];

/// Hides credentials and addresses in text from git or `gh`, and keeps it short.
pub(super) fn redact(text: &str) -> String {
    let mut out = String::new();
    for line in text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
    {
        if !out.is_empty() {
            out.push_str("; ");
        }
        out.push_str(&redact_line(line));
        if out.len() > MAX_LEN {
            break;
        }
    }
    if out.len() > MAX_LEN {
        let mut end = MAX_LEN;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push('~');
    }
    out
}

fn redact_line(line: &str) -> String {
    // ASCII lowering keeps every byte offset, so a position found in it is valid in `line`.
    if let Some(at) = line.to_ascii_lowercase().find("authorization:") {
        return format!("{}authorization: ***", &line[..at]);
    }
    mask_tokens(&mask_assignments(&mask_scp(&mask_urls(line))))
}

/// `user@host:path`, the form of an address that has no scheme, becomes `<url>`.
fn mask_scp(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.chars() {
        if c.is_whitespace() || matches!(c, '\'' | '"' | '(' | ')' | '<' | '>' | ',' | ';') {
            flush_scp(&mut word, &mut out);
            out.push(c);
        } else {
            word.push(c);
        }
    }
    flush_scp(&mut word, &mut out);
    out
}

fn flush_scp(word: &mut String, out: &mut String) {
    let address = word
        .split_once('@')
        .is_some_and(|(user, rest)| !user.is_empty() && rest.contains(':'));
    out.push_str(if address { "<url>" } else { word.as_str() });
    word.clear();
}

/// `scheme://anything` becomes `<url>`, up to the next space, quote or bracket.
fn mask_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let head = &rest[..at];
        let scheme_start = head
            .char_indices()
            .rev()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(*c, '+' | '-' | '.')))
            .map_or(0, |(index, c)| index + c.len_utf8());
        out.push_str(&head[..scheme_start]);
        out.push_str("<url>");
        let after = &rest[at + 3..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | ')' | '>' | '<'))
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// The position after the name of the first `name=` in `lower` at or after `from`.
fn next_secret(lower: &str, from: usize) -> Option<usize> {
    SECRET_NAMES
        .iter()
        .filter_map(|name| {
            lower[from..]
                .find(*name)
                .map(|at| (from + at, from + at + name.len()))
        })
        .min_by_key(|(start, _)| *start)
        .map(|(_, value_start)| value_start)
}

/// `password=hunter2&x=1` becomes `password=***&x=1`.
fn mask_assignments(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some(value_start) = next_secret(&lower, search) {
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
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
            word.push(c);
        } else {
            flush_word(&mut word, &mut out);
            out.push(c);
        }
    }
    flush_word(&mut word, &mut out);
    out
}

fn flush_word(word: &mut String, out: &mut String) {
    if TOKEN_PREFIXES.iter().any(|prefix| word.starts_with(prefix)) {
        out.push_str("***");
    } else {
        out.push_str(word);
    }
    word.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches a credential, or an address that holds one, surviving in the text of an error.
    #[test]
    fn credentials_in_what_git_prints_are_hidden() {
        for (input, secret) in [
            (
                "fatal: unable to access 'https://alice:canary@example.com/x.git/': timed out",
                "canary",
            ),
            (
                "fatal: unable to access 'https://ghp_canary@example.com/x.git'",
                "ghp_",
            ),
            (
                "remote: Invalid username or password. info=password=canary&x=1",
                "canary",
            ),
            ("> Authorization: Basic Y2FuYXJ5", "Y2FuYXJ5"),
            ("failed with token github_pat_canary", "github_pat_"),
            (
                "ssh://deploy:canary@example.com/x.git and https://bob:canary@host/y",
                "canary",
            ),
        ] {
            let redacted = redact(input);
            assert!(!redacted.contains(secret), "{input:?} became {redacted:?}");
        }
    }

    /// Catches an address leaking into a message, and a message that is no longer bounded.
    #[test]
    fn addresses_are_replaced_whole_and_the_rest_is_kept_and_bounded() {
        assert_eq!(
            redact(
                "fatal: unable to access 'https://alice:canary@example.com/x.git/': Could not resolve host"
            ),
            "fatal: unable to access '<url>': Could not resolve host"
        );
        // An address without a scheme names its host just the same.
        assert_eq!(
            redact("fatal: could not read from 'git@example.org:owner/data.git'"),
            "fatal: could not read from '<url>'"
        );
        assert_eq!(
            redact("git@example.org: Permission denied (publickey)."),
            "<url> Permission denied (publickey)."
        );
        assert!(redact(&"x".repeat(100_000)).len() < 2 * MAX_LEN);
    }
}
