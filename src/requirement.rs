//! A requirement, as an agent asks for a package: a name, with
//! optional extras and an optional version specifier, as pip writes
//! one.
//!
//! The rules:
//!
//! 1. **A requirement names a package on the index, and nothing
//!    else.** `requests`, `numpy>=2,<3`, `httpx[http2]==0.28.*`.
//! 2. **What is no such name is refused**: an option, which begins
//!    with `-`; a URL; a path to a file; a direct reference, which has
//!    an `@`; and a marker, which has a `;`. Each of them makes pip
//!    fetch or do something other than install a named package.
//! 3. **A package's name is the same however it is written.**
//!    `Typing_Extensions`, `typing-extensions` and `typing.extensions`
//!    are one package: a name is normalized, and a package is kept,
//!    listed and compared by its normalized name.

/// `name`, normalized: lowercase, with each run of `-`, `_` and `.` one
/// `-`. Rule 3.
pub fn normalized(name: &str) -> String {
    let mut normal = String::with_capacity(name.len());
    let mut separated = false;
    for character in name.trim().chars() {
        if matches!(character, '-' | '_' | '.') {
            separated = true;
        } else {
            if separated && !normal.is_empty() {
                normal.push('-');
            }
            separated = false;
            normal.extend(character.to_lowercase());
        }
    }
    normal
}

/// Whether `name` is one a package or an extra may have: letters and
/// digits, with `-`, `_` and `.` between them.
fn named(name: &str) -> bool {
    let inner = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
    let bytes = name.as_bytes();
    match (bytes.first(), bytes.last()) {
        (Some(first), Some(last)) => first.is_ascii_alphanumeric() && last.is_ascii_alphanumeric() && bytes.iter().all(|byte| inner(*byte)),
        _ => false,
    }
}

/// A requirement that was read: rule 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    /// The package's normalized name.
    pub name: String,
    /// Its extras, as `[a,b]`, or nothing.
    pub extras: String,
    /// The requirement whole, as pip is given it: with no space in it.
    pub written: String,
}

impl Requirement {
    /// The requirement of this package, with its extras, at exactly
    /// `version`.
    pub fn pinned(&self, version: &str) -> String {
        format!("{}{}=={version}", self.name, self.extras)
    }
}

/// `rest`, what follows a requirement's name, with its spaces taken
/// out; `None` where a space parts two things it would join, as the
/// two numbers of `>=2 3`.
fn closed(rest: &str) -> Option<String> {
    let beside = |character: Option<char>| character.is_none_or(|character| matches!(character, ',' | '<' | '>' | '=' | '!' | '~' | '[' | ']'));
    let characters: Vec<char> = rest.chars().collect();
    let mut closed = String::with_capacity(rest.len());
    for (at, character) in characters.iter().enumerate() {
        if !character.is_whitespace() {
            closed.push(*character);
            continue;
        }
        let before = characters[..at].iter().rev().find(|character| !character.is_whitespace()).copied();
        let after = characters[at..].iter().find(|character| !character.is_whitespace()).copied();
        if !beside(before) && !beside(after) {
            return None;
        }
    }
    Some(closed)
}

/// The requirement `text` says, or why it is none: rules 1 and 2.
pub fn parse(text: &str) -> Result<Requirement, String> {
    let trimmed = text.trim();
    let refused = |why: &str| Err(format!("{text:?} is not a requirement this tool installs: {why}. A requirement is a package's name, with optional extras and an optional version, as `requests`, `numpy>=2,<3` or `httpx[http2]`"));
    if trimmed.is_empty() {
        return refused("it is empty");
    }
    // Rule 2.
    if trimmed.split_whitespace().any(|word| word.starts_with('-')) {
        return refused("it has an option in it, and options are not taken");
    }
    if trimmed.contains("://") || trimmed.contains('/') || trimmed.contains('\\') {
        return refused("it is a URL or a path, and only a package named on the index is installed");
    }
    if trimmed.contains('@') {
        return refused("it is a direct reference, and only a package named on the index is installed");
    }
    if trimmed.contains(';') {
        return refused("it has a marker, and a marker is not taken");
    }
    // The name ends where the extras or the version begin.
    let end = trimmed.find(|character: char| !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))).unwrap_or(trimmed.len());
    let (name, rest) = trimmed.split_at(end);
    if !named(name) {
        return refused("it does not begin with a package's name");
    }
    let Some(rest) = closed(rest) else {
        return refused("a space parts two things that are not one requirement");
    };
    let (extras, specifier) = match rest.strip_prefix('[') {
        Some(after) => match after.split_once(']') {
            Some((inside, specifier)) => {
                if inside.is_empty() || !inside.split(',').all(named) {
                    return refused("its extras are not names");
                }
                (format!("[{inside}]"), specifier.to_string())
            }
            None => return refused("its extras are not closed"),
        },
        None => (String::new(), rest.clone()),
    };
    let versioned = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'*' | b'+' | b'!' | b'<' | b'>' | b'=' | b'~' | b',' | b'_' | b'-');
    if !specifier.is_empty() && (!specifier.starts_with(['<', '>', '=', '!', '~']) || !specifier.bytes().all(versioned)) {
        return refused("its version is not a version specifier");
    }
    Ok(Requirement { name: normalized(name), written: format!("{name}{extras}{specifier}"), extras })
}

/// The name `text` says, normalized, or why it is none: what an
/// uninstall is given.
pub fn name(text: &str) -> Result<String, String> {
    let name = text.trim();
    if !named(name) {
        return Err(format!("{text:?} is not a package's name: a package is uninstalled by its name alone, as `requests`"));
    }
    Ok(normalized(name))
}

/// The package a requirement of a package's own metadata names,
/// normalized: `idna<4,>=2.5` names `idna`, and `PySocks!=1.5.7;
/// extra == "socks"` names `pysocks`.
pub fn required(requirement: &str) -> String {
    let end = requirement.find(|character: char| !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))).unwrap_or(requirement.len());
    normalized(&requirement[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_the_same_however_it_is_written() {
        for written in ["typing-extensions", "Typing_Extensions", "typing.extensions", "TYPING--_.EXTENSIONS", " typing_extensions "] {
            assert_eq!(normalized(written), "typing-extensions", "{written}");
        }
        assert_eq!(normalized("Flask"), "flask");
        assert_eq!(required("idna<4,>=2.5"), "idna");
        assert_eq!(required("PySocks!=1.5.7,>=1.5.6; extra == \"socks\""), "pysocks");
        assert_eq!(required("charset_normalizer (<4,>=2)"), "charset-normalizer");
    }

    #[test]
    fn a_requirement_is_a_name_with_extras_and_a_version() {
        let read = |text: &str| parse(text).expect(text);
        assert_eq!(read("requests"), Requirement { name: "requests".to_string(), extras: String::new(), written: "requests".to_string() });
        assert_eq!(read(" numpy >= 2, < 3 ").written, "numpy>=2,<3");
        assert_eq!(read("numpy>=2,<3").name, "numpy");
        let extra = read("HTTPX[http2,socks]==0.28.*");
        assert_eq!((extra.name.as_str(), extra.extras.as_str(), extra.written.as_str()), ("httpx", "[http2,socks]", "HTTPX[http2,socks]==0.28.*"));
        assert_eq!(extra.pinned("0.28.1"), "httpx[http2,socks]==0.28.1");
        assert_eq!(read("zope.interface~=7.0").name, "zope-interface");
        assert_eq!(read("torch==2.5.0+cpu").written, "torch==2.5.0+cpu");
        assert_eq!(read("idna!=3.0").pinned("3.21"), "idna==3.21");
    }

    #[test]
    fn what_names_no_package_on_the_index_is_refused() {
        for wrong in [
            "",
            "  ",
            "--index-url=https://example.com/simple",
            "-r requirements.txt",
            "-e .",
            "https://example.com/x-1.0-py3-none-any.whl",
            "./x-1.0-py3-none-any.whl",
            "C:\\x.whl",
            "x @ https://example.com/x.whl",
            "requests; python_version < '3'",
            "requests[",
            "requests[]",
            "requests[a b]>=1",
            "requests 2.0",
            "requests>=2 --no-deps",
            "requests>=2 3",
            "requests >= 2 , < 3 x",
            "_requests",
            "requests$(id)",
            "requests>=2`id`",
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
        assert_eq!(name(" Requests "), Ok("requests".to_string()));
        for wrong in ["", "requests>=2", "requests[socks]", "-y", "a b", "../x"] {
            assert!(name(wrong).is_err(), "{wrong:?}");
        }
    }
}
