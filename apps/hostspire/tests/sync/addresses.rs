//! Which addresses of the data repository are accepted.

use super::sync::{SyncError, check_remote};

#[test]
fn only_addresses_that_cannot_carry_a_credential_or_reach_a_local_path_are_accepted() {
    // Catches an address form that smuggles a credential, a local path, an unencrypted transport or
    // a helper program into git; each refused case breaks a different rule.
    for accepted in [
        "https://example.org/owner/data.git",
        "HTTPS://Example.org:8443/owner/data",
        "ssh://git@example.org/owner/data.git",
        "git@example.org:owner/data.git",
        // An IPv6 host has `::` in it, which only a remote helper must not.
        "https://[::1]/owner/data.git",
        "ssh://git@[2001:db8::1]:2222/owner/data.git",
    ] {
        assert!(check_remote(accepted).is_ok(), "{accepted}");
    }
    for refused in [
        "https://alice:canary@example.org/owner/data.git",
        "https://alice@example.org/owner/data.git",
        "https://example.org/owner/data.git?token=abc",
        "https://example.org/owner/data.git#fragment",
        "https://example.org",
        "ssh://alice:canary@example.org/owner/data.git",
        "http://example.org/owner/data.git",
        "git://example.org/owner/data.git",
        "file:///srv/data.git",
        "ext::git-helper",
        "ext::https://example.org/data.git",
        "/srv/data.git",
        "C:\\data.git",
        "../data.git",
        "ssh://-oProxyCommand=x/data.git",
        "-oProxyCommand=x@example.org:data.git",
        "git@-example.org:data.git",
        "https://example.org/data .git",
        "",
    ] {
        assert!(
            matches!(check_remote(refused), Err(SyncError::InvalidRemote(_))),
            "{refused}"
        );
    }
}
