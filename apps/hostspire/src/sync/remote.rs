//! The rules for the address of the data repository.
//!
//! Only forms that cannot carry a credential in the address, reach a local path or run a helper are
//! accepted: `https://host/path`, `ssh://host/path` and `user@host:path`. The rules apply to the
//! address as git will use it, after `insteadOf` rewrites, and the address is never repeated in an
//! error because it could hold a credential.

use super::SyncError;

fn refuse<T>(reason: &'static str) -> Result<T, SyncError> {
    Err(SyncError::InvalidRemote(reason))
}

/// Checks that `url` is an address hostspire may use as its data repository.
///
/// Accepted are `https://host/path` without credentials, query or fragment, `ssh://[user@]host[:port]/path`
/// and `user@host:path`; a host may be an IPv6 address in brackets. Local paths, `file://`, `http://`, `git://`, remote helpers such as `ext::`,
/// credentials in the address and a host that starts with `-` are refused.
///
/// # Errors
///
/// [`SyncError::InvalidRemote`] with the rule that the address breaks. The address is not repeated.
pub fn check_remote(url: &str) -> Result<(), SyncError> {
    validate(url, false)
}

/// The same check, which the test transport may widen to local repositories.
pub(super) fn validate(url: &str, allow_local: bool) -> Result<(), SyncError> {
    if url.is_empty() {
        return refuse("the address is empty");
    }
    if !url.is_ascii()
        || url
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return refuse("the address has spaces, control characters or characters outside ASCII");
    }
    if allow_local && is_local(url) {
        return Ok(());
    }
    // A helper is named before the first `://`, or by the whole address when it has none. A `::` after
    // it is only the address of an IPv6 host, such as `https://[::1]/path`.
    let scheme = url.split_once("://").map_or(url, |(scheme, _)| scheme);
    if scheme.contains("::") {
        return refuse("remote helpers such as ext:: are never used");
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") {
        return refuse("http is not encrypted; use https");
    }
    if lower.starts_with("git://") {
        return refuse("git:// is neither encrypted nor authenticated");
    }
    if lower.starts_with("file://") {
        return refuse("local repositories are not accepted");
    }
    if let Some(rest) = strip_prefix_ci(url, "https://") {
        return https(rest);
    }
    if let Some(rest) = strip_prefix_ci(url, "ssh://") {
        return ssh(rest);
    }
    if url.contains("://") {
        return refuse("only https, ssh and user@host:path addresses are accepted");
    }
    scp_like(url)
}

/// `text` without `prefix` when it starts with it, whatever the case.
pub(super) fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

fn https(rest: &str) -> Result<(), SyncError> {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') {
        return refuse("credentials in the address");
    }
    if tail.contains('?') {
        return refuse("a query in the address");
    }
    if tail.contains('#') {
        return refuse("a fragment in the address");
    }
    host_and_port(authority)?;
    if tail.len() < 2 {
        return refuse("the address has no repository path");
    }
    Ok(())
}

fn ssh(rest: &str) -> Result<(), SyncError> {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if tail.contains('?') {
        return refuse("a query in the address");
    }
    if tail.contains('#') {
        return refuse("a fragment in the address");
    }
    let host = match authority.rsplit_once('@') {
        Some((user, host)) => {
            if user.contains(':') {
                return refuse("credentials in the address");
            }
            user_name(user)?;
            host
        }
        None => authority,
    };
    host_and_port(host)?;
    if tail.len() < 2 {
        return refuse("the address has no repository path");
    }
    Ok(())
}

/// `user@host:path`, as ssh accepts it.
fn scp_like(url: &str) -> Result<(), SyncError> {
    let Some((authority, path)) = url.split_once(':') else {
        return refuse(
            "not a remote address; use https://host/path, ssh://host/path or user@host:path",
        );
    };
    let Some((user, host)) = authority.split_once('@') else {
        return refuse("local paths are not accepted; use https://host/path or user@host:path");
    };
    user_name(user)?;
    host_name(host)?;
    if path.is_empty() || path.starts_with('-') {
        return refuse("the address has no repository path");
    }
    Ok(())
}

fn user_name(user: &str) -> Result<(), SyncError> {
    let plain = !user.is_empty()
        && !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if plain {
        Ok(())
    } else {
        refuse("the user name of the address is not a plain name")
    }
}

fn host_and_port(authority: &str) -> Result<(), SyncError> {
    if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((inner, after)) = bracketed.split_once(']') else {
            return refuse("the host of the address is not valid");
        };
        let plain = !inner.is_empty() && inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':');
        if !plain {
            return refuse("the host of the address is not valid");
        }
        return match after {
            "" => Ok(()),
            _ => port(after.strip_prefix(':')),
        };
    }
    match authority.rsplit_once(':') {
        Some((host, number)) => {
            host_name(host)?;
            port(Some(number))
        }
        None => host_name(authority),
    }
}

fn port(number: Option<&str>) -> Result<(), SyncError> {
    match number {
        Some(digits)
            if !digits.is_empty()
                && digits.len() <= 5
                && digits.chars().all(|c| c.is_ascii_digit()) =>
        {
            Ok(())
        }
        _ => refuse("the port of the address is not a number"),
    }
}

fn host_name(host: &str) -> Result<(), SyncError> {
    if host.starts_with('-') {
        return refuse("the host starts with a dash, which git would read as an option");
    }
    let plain = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if plain {
        Ok(())
    } else {
        refuse("the host of the address is not valid")
    }
}

/// Local repositories and a loopback `http` server, which only the test transport accepts.
fn is_local(url: &str) -> bool {
    #[cfg(feature = "test-transport")]
    {
        let lower = url.to_ascii_lowercase();
        lower.starts_with("file://")
            || lower.starts_with("http://127.0.0.1:")
            || url.starts_with('/')
            || std::path::Path::new(url).is_absolute()
    }
    #[cfg(not(feature = "test-transport"))]
    {
        let _ = url;
        false
    }
}
