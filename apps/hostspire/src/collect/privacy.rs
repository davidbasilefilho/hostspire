//! Removing what identifies the person or the machine from text before it leaves the module.
//!
//! Everything this module returns that came from free text, such as the summary of a log entry,
//! the reason a source is unavailable or the name of a project, passes through [`Redactor`]. It
//! removes user names, host names, home folders, directories of paths, network addresses and
//! serial numbers, and leaves one short line.

use std::path::Path;

use hostspire_platform::Identity;

/// Longest text a redacted line keeps, in characters.
const MAX_CHARS: usize = 240;

/// The longest version of a program that is kept.
const MAX_VERSION: usize = 64;

const USER: &str = "<user>";
const HOST: &str = "<host>";
const ADDRESS: &str = "<address>";
const SERIAL: &str = "<serial>";
const PATH: &str = "<path>";

/// Removes identifying details from text.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    users: Vec<String>,
    hosts: Vec<String>,
    homes: Vec<String>,
}

impl Redactor {
    /// A redactor for the names and folders of `identity`.
    #[must_use]
    pub fn new(identity: &Identity) -> Redactor {
        Redactor {
            users: identity.user_names.clone(),
            hosts: identity.host_names.clone(),
            homes: identity
                .home_dirs
                .iter()
                .map(|home| home.to_string_lossy().into_owned())
                // A home such as `/` would turn every path separator into a placeholder.
                .filter(|home| home.chars().count() >= 4)
                .collect(),
        }
    }

    /// A redactor for this machine and the current user.
    #[must_use]
    pub fn for_this_machine() -> Redactor {
        Redactor::new(&hostspire_platform::identity())
    }

    /// `input` as one short line without identifying details. Paths become their file name,
    /// addresses and serial numbers become placeholders, and the names of the user and of the
    /// machine become placeholders wherever they occur.
    #[must_use]
    pub fn text(&self, input: &str) -> String {
        let line = self.without_homes(input);
        let mut words: Vec<String> = Vec::new();
        let mut serial_next = false;
        let mut previous = String::new();
        for token in line.split_whitespace() {
            let (before, core, after) = peel(token);
            let lower = core.to_ascii_lowercase();
            let key = lower.split([':', '=']).next().unwrap_or("");
            if serial_next && !core.is_empty() {
                // `serial number: X` and `serial no. X`: the words after `serial` keep the mark.
                if matches!(key, "number" | "no" | "no.") {
                    words.push(token.to_owned());
                } else {
                    words.push(format!("{before}{SERIAL}{after}"));
                    serial_next = false;
                }
                previous = key.to_owned();
                continue;
            }
            serial_next = false;
            if is_serial_label(key) {
                match core.split_once(['=', ':']) {
                    Some((name, value)) if !value.is_empty() => {
                        words.push(format!("{before}{name}={SERIAL}{after}"));
                    }
                    _ => {
                        serial_next = true;
                        words.push(token.to_owned());
                    }
                }
                previous = key.to_owned();
                continue;
            }
            let version = is_version_word(&previous);
            words.push(format!("{before}{}{after}", redact_core(core, version)));
            previous = key.to_owned();
        }
        let mut line = self.without_names(&words.join(" "));
        // A name of one or two letters is part of too many words, so only the whole word goes.
        for (names, placeholder) in [(&self.hosts, HOST), (&self.users, USER)] {
            for name in names.iter().filter(|name| !is_long(name)) {
                line = replace_word(&line, name, placeholder);
            }
        }
        truncate(&line)
    }

    /// The version in `input`, which another program wrote about itself and may hold anything:
    /// only the leading version number is kept, without build metadata such as the name of the
    /// machine that built it.
    #[must_use]
    pub fn version(&self, input: &str) -> Option<String> {
        // Some programs write their version as `1, 2, 3, 4`.
        let input = input.trim().replace(", ", ".");
        let end = input
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')))
            .unwrap_or(input.len());
        let version = &input[..end];
        let number = version.trim_start_matches(['v', 'V']);
        (number.starts_with(|c: char| c.is_ascii_digit()) && version.len() <= MAX_VERSION)
            .then(|| self.names(version))
    }

    /// `input` with the home folders, the names of the user and the name of the machine
    /// replaced, and nothing else. For text that holds no paths or addresses, such as the names
    /// of parts of the machine, where more would damage version numbers.
    #[must_use]
    pub fn names(&self, input: &str) -> String {
        truncate(&self.without_names(&self.without_homes(input)))
    }

    fn without_homes(&self, input: &str) -> String {
        let mut line = input.to_owned();
        for home in &self.homes {
            line = replace_ignoring_case(&line, home, "~");
            line = replace_ignoring_case(&line, &home.replace('\\', "/"), "~");
        }
        line
    }

    /// The machine before the user: `HOST\user` names both.
    fn without_names(&self, input: &str) -> String {
        let mut result = input.to_owned();
        for name in &self.hosts {
            if is_long(name) {
                result = replace_ignoring_case(&result, name, HOST);
            }
        }
        for name in &self.users {
            if is_long(name) {
                result = replace_ignoring_case(&result, name, USER);
            }
        }
        result
    }
}

/// Whether a name is long enough to be replaced inside other words too.
fn is_long(name: &str) -> bool {
    name.chars().count() >= 3
}

/// Whether a word names a serial number.
fn is_serial_label(key: &str) -> bool {
    matches!(
        key,
        "serial" | "serialnumber" | "serial_number" | "serial-number" | "s/n" | "sn"
    )
}

/// Words after which four dotted numbers are a version, not an address.
fn is_version_word(word: &str) -> bool {
    matches!(
        word,
        "version" | "driver" | "build" | "ver" | "v" | "release" | "firmware" | "bios" | "revision"
    )
}

/// Splits punctuation that wraps a word, or ends its sentence, from the word.
fn peel(token: &str) -> (&str, &str, &str) {
    const WRAP: &[char] = &['"', '\'', '(', ')', '[', ']', '{', '}', '<', '>', ',', ';'];
    let start = token.len() - token.trim_start_matches(WRAP).len();
    let ends = |c: char| WRAP.contains(&c) || matches!(c, '.' | ':' | '!' | '?');
    let end = token.trim_end_matches(ends).len().max(start);
    (&token[..start], &token[start..end], &token[end..])
}

/// A word that is a path, an address or contains one as `key=value`.
fn redact_core(core: &str, version: bool) -> String {
    if let Some((key, value)) = core.split_once('=')
        && !key.is_empty()
        && !key.contains(['/', '\\'])
    {
        let version = version || is_version_word(&key.to_ascii_lowercase());
        return format!("{key}={}", redact_core(value, version));
    }
    if is_address(core, version) {
        return ADDRESS.to_owned();
    }
    // `peer:10.0.0.1`, where the label is a plain word.
    if let Some((label, value)) = core.split_once(':')
        && !label.is_empty()
        && label.chars().all(|c| c.is_ascii_alphabetic())
        && is_address(value, version)
    {
        return format!("{label}:{ADDRESS}");
    }
    if is_path(core) {
        return file_name_of(core).unwrap_or_else(|| PATH.to_owned());
    }
    core.to_owned()
}

fn file_name_of(path: &str) -> Option<String> {
    let name = path
        .trim_end_matches(['/', '\\', ':', '.'])
        .rsplit(['/', '\\'])
        .next()?;
    // A name is kept only when it can be one: a folder named after a user would still leak.
    let name = name.trim_matches(['"', '\'']);
    (!name.is_empty() && name != "~" && Path::new(name).extension().is_some())
        .then(|| name.to_owned())
}

/// Starts like an absolute path: a drive, a share, a root or the home shorthand.
fn is_path(word: &str) -> bool {
    let bytes = word.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let share = word.starts_with("\\\\");
    let rooted = word.starts_with('/') && word[1..].contains('/');
    let home = word.starts_with("~/") || word.starts_with("~\\");
    drive || share || rooted || home
}

/// An IPv4 or IPv6 address, with or without a port or a network size, or a hardware address. `version` says
/// the word follows `version`, `driver` or the like: four dotted numbers there are a version.
fn is_address(word: &str, version: bool) -> bool {
    let word = without_network_size(word);
    (!version && is_ipv4(without_port(word))) || is_ipv6(without_brackets(word)) || is_mac(word)
}

/// `10.0.0.0/8` without the `/8`.
fn without_network_size(word: &str) -> &str {
    match word.split_once('/') {
        Some((address, size))
            if (1..=3).contains(&size.len()) && size.chars().all(|c| c.is_ascii_digit()) =>
        {
            address
        }
        _ => word,
    }
}

/// `[fe80::1]:443` without the brackets and the port. The opening bracket may be gone already.
fn without_brackets(word: &str) -> &str {
    let inner = word.trim_start_matches('[');
    match inner.split_once(']') {
        Some((address, rest))
            if rest.is_empty()
                || rest
                    .strip_prefix(':')
                    .is_some_and(|port| port.chars().all(|c| c.is_ascii_digit())) =>
        {
            address
        }
        _ => inner,
    }
}

fn without_port(word: &str) -> &str {
    match word.rsplit_once(':') {
        Some((host, port))
            if host.contains('.')
                && !port.is_empty()
                && port.chars().all(|c| c.is_ascii_digit()) =>
        {
            host
        }
        _ => word,
    }
}

fn is_ipv4(word: &str) -> bool {
    let mut count = 0;
    for part in word.split('.') {
        count += 1;
        let number = !part.is_empty()
            && part.len() <= 3
            && part.chars().all(|c| c.is_ascii_digit())
            && part.parse::<u16>().is_ok_and(|value| value <= 255);
        if !number {
            return false;
        }
    }
    count == 4
}

/// Eight groups of hexadecimal digits, or fewer with one `::`. A clock time such as `10:20:30`
/// has neither and stays.
fn is_ipv6(word: &str) -> bool {
    let word = word
        .split_once('%')
        .map_or(word, |(address, _zone)| address);
    let hex = |group: &str| group.len() <= 4 && group.chars().all(|c| c.is_ascii_hexdigit());
    match word.matches("::").count() {
        0 => {
            let groups: Vec<&str> = word.split(':').collect();
            groups.len() == 8 && groups.iter().all(|group| !group.is_empty() && hex(group))
        }
        1 => {
            let groups: Vec<&str> = word.split(':').filter(|group| !group.is_empty()).collect();
            groups.len() <= 7 && !groups.is_empty() && groups.iter().all(|group| hex(group))
        }
        _ => false,
    }
}

/// Six pairs of hexadecimal digits separated by `:` or `-`.
fn is_mac(word: &str) -> bool {
    [':', '-'].into_iter().any(|separator| {
        let groups: Vec<&str> = word.split(separator).collect();
        groups.len() == 6
            && groups
                .iter()
                .all(|group| group.len() == 2 && group.chars().all(|c| c.is_ascii_hexdigit()))
    })
}

/// Replaces every occurrence of `needle`, ignoring ASCII case.
fn replace_ignoring_case(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_owned();
    }
    // ASCII lowercasing keeps every byte offset and every character boundary, so the positions
    // found in the copy are valid in the original.
    let lower = haystack.to_ascii_lowercase();
    let wanted = needle.to_ascii_lowercase();
    let mut result = String::with_capacity(haystack.len());
    let mut from = 0;
    while let Some(found) = lower[from..].find(&wanted) {
        let start = from + found;
        let end = start + wanted.len();
        result.push_str(&haystack[from..start]);
        result.push_str(replacement);
        from = end;
    }
    result.push_str(&haystack[from..]);
    result
}

/// Replaces `needle` where it stands as a word of its own, ignoring ASCII case.
fn replace_word(haystack: &str, needle: &str, replacement: &str) -> String {
    haystack
        .split_inclusive(|c: char| !c.is_alphanumeric())
        .map(|piece| {
            let word = piece.trim_end_matches(|c: char| !c.is_alphanumeric());
            if word.eq_ignore_ascii_case(needle) {
                format!("{replacement}{}", &piece[word.len()..])
            } else {
                piece.to_owned()
            }
        })
        .collect()
}

fn truncate(text: &str) -> String {
    match text.char_indices().nth(MAX_CHARS) {
        Some((index, _)) => text[..index].to_owned(),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn redactor() -> Redactor {
        Redactor::new(&Identity {
            user_names: vec!["alice".to_owned(), "al".to_owned()],
            home_dirs: vec![
                PathBuf::from(r"C:\Users\alice"),
                PathBuf::from("/home/alice"),
            ],
            host_names: vec!["ALICE-PC".to_owned()],
        })
    }

    // Mistake caught: a log entry leaks the user, the machine, a home folder, a directory, an
    // address or a serial number into stored text.
    #[test]
    fn nothing_that_identifies_the_person_or_the_machine_survives() {
        let canaries = [
            "alice",
            "ALICE-PC",
            r"C:\Users",
            "/home",
            "192.168.1.20",
            "fe80::1c2d:3e4f",
            "aa:bb:cc:dd:ee:ff",
            "AA-BB-CC-DD-EE-FF",
            "SN0123456789",
            "Documents",
        ];
        let text = r#"Faulting application name: game.exe, path: C:\Users\alice\Documents\Games\game.exe
            user ALICE-PC\Alice opened /home/alice/.config/game/save.dat from 192.168.1.20:443
            via [fe80::1c2d:3e4f] adapter aa:bb:cc:dd:ee:ff and AA-BB-CC-DD-EE-FF,
            disk serial number: SN0123456789 ok"#;
        let clean = redactor().text(text);
        for canary in canaries {
            assert!(
                !clean.to_lowercase().contains(&canary.to_lowercase()),
                "{canary} survived in: {clean}"
            );
        }
        assert!(!clean.contains('\n'), "one line");
        // The useful part stays.
        assert!(clean.contains("game.exe") && clean.contains("save.dat"));
    }

    // Mistake caught: an address keeps its place in the text because of what is written around it.
    #[test]
    fn addresses_are_found_whatever_is_written_around_them() {
        for text in [
            "no route to 192.168.1.20.",
            "server 192.168.1.20: not responding",
            "peer:192.168.1.20 is gone",
            "network 192.168.1.20/24 is down",
            "closed by [fe80::1c2d:3e4f]:443",
            "closed by fe80::1c2d:3e4f!",
        ] {
            let clean = redactor().text(text);
            assert!(
                !clean.contains("192.168") && !clean.contains("fe80"),
                "{text} became {clean}"
            );
        }
    }

    // Mistake caught: what a program says about its own version carries the builder's name or
    // address, or an ordinary version is lost.
    #[test]
    fn a_version_keeps_its_number_and_nothing_else() {
        let redactor = redactor();
        let version = |text| redactor.version(text);
        assert_eq!(version("1.2.3+alice.alice-pc").as_deref(), Some("1.2.3"));
        assert_eq!(
            version("10.0.1.2 (built by someone@host)").as_deref(),
            Some("10.0.1.2")
        );
        assert_eq!(version("1, 2, 3, 4").as_deref(), Some("1.2.3.4"));
        assert_eq!(version("v2.0-beta_1").as_deref(), Some("v2.0-beta_1"));
        assert_eq!(version("someone@host 1.0"), None);
    }

    // Mistake caught: redaction damages ordinary text, such as short names or words that merely
    // look like paths or addresses, or leaves a long line.
    #[test]
    fn ordinary_text_is_kept_and_the_line_is_bounded() {
        let redactor = redactor();
        assert_eq!(
            redactor.text("The driver version 31.0.101.5 reset at 10:20:30, error 0x1e"),
            "The driver version 31.0.101.5 reset at 10:20:30, error 0x1e"
        );
        assert_eq!(redactor.text("a /b and 1/2 of c:d"), "a /b and 1/2 of c:d");
        // A name shorter than three characters is not removed from the words that contain it.
        assert_eq!(redactor.text("also fell"), "also fell");
        assert!(!redactor.text("owned by al.").contains("al."));
        let long = "x ".repeat(1000);
        assert!(redactor.text(&long).chars().count() <= MAX_CHARS);
    }
}
