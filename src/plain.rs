// SPDX-License-Identifier: GPL-3.0-only
//! Plain words for the operating system's and the network library's errors, the same in every
//! Ctrl app (canonical copy: ctrl-tools/shared-plain/plain.rs; `plainerr.py <App>` installs it
//! with its translations). Nobody should read "Connection refused (os error 111)" or "error
//! sending request for url (…)": a person gets "The server refused the connection".

// An app uses the entry points it needs.
#![allow(dead_code)]

use crate::i18n::t;

/// The number in the last "(os error N)" of `s`.
fn os_code(s: &str) -> Option<i32> {
    let i = s.rfind("(os error ")?;
    let rest = &s[i + 10..];
    rest[..rest.find(')')?].parse().ok()
}

/// What is known about the failure text `s` (one error's text or a whole chain joined with ": "),
/// in the phone's language; None when nothing in it is recognised.
pub fn known(s: &str) -> Option<&'static str> {
    let l = s.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| l.contains(w));
    match os_code(s) {
        // ENETDOWN, ENETUNREACH
        Some(100 | 101) => return Some(t("No network connection")),
        // ECONNREFUSED
        Some(111) => return Some(t("The server refused the connection")),
        // ETIMEDOUT, EHOSTDOWN, EHOSTUNREACH
        Some(110 | 112 | 113) => return Some(t("The server didn't answer")),
        // EPIPE, ECONNABORTED, ECONNRESET
        Some(32 | 103 | 104) => return Some(t("The connection was interrupted")),
        // ENOENT
        Some(2) => return Some(t("The file or folder doesn't exist")),
        // EPERM, EACCES, EROFS
        Some(1 | 13 | 30) => return Some(t("No permission to read or write there")),
        // ENOSPC, EDQUOT
        Some(28 | 122) => return Some(t("There's no space left")),
        // EADDRINUSE
        Some(98) => return Some(t("The port is already in use")),
        _ => {}
    }
    if has(&["failed to lookup address", "name or service not known", "name does not resolve", "dns error", "no address associated", "temporary failure in name resolution"]) {
        Some(t("The server's name wasn't found"))
    } else if has(&["timed out", "deadline has elapsed", "timeout"]) {
        Some(t("The server didn't answer"))
    } else if has(&["connection reset", "broken pipe", "connection closed before", "unexpected eof", "unexpected end of file", "incompletemessage", "connection aborted"]) {
        Some(t("The connection was interrupted"))
    } else if has(&["network is unreachable", "network unreachable", "network is down"]) {
        Some(t("No network connection"))
    } else if has(&["connection refused"]) {
        Some(t("The server refused the connection"))
    } else {
        None
    }
}

/// `s` in plain words: the known sentence, or `s` without what only a programmer reads (the
/// "(os error N)" and the request's address).
pub fn cause(s: &str) -> String {
    if let Some(k) = known(s) {
        return k.to_string();
    }
    let mut out = s.to_string();
    while let Some(i) = out.find(" (os error ") {
        let end = out[i..].find(')').map(|e| i + e + 1).unwrap_or(out.len());
        out.replace_range(i..end, "");
    }
    while let Some(i) = out.find(" for url (") {
        let end = out[i..].find(')').map(|e| i + e + 1).unwrap_or(out.len());
        out.replace_range(i..end, "");
    }
    out.trim().to_string()
}

/// A message the app wrote with the system's text behind it ("Reading failed: Permission denied
/// (os error 13)"): the app's words stay, the system's become plain.
pub fn tail(s: &str) -> String {
    match s.split_once(": ") {
        Some((head, rest)) => match known(rest) {
            Some(k) => format!("{head}: {k}"),
            None => cause(s),
        },
        None => cause(s),
    }
}

/// The failure `e` in plain words, from its whole chain of causes.
pub fn error(e: &dyn std::error::Error) -> String {
    let mut all = e.to_string();
    let mut cur = e.source();
    let mut last = None;
    while let Some(c) = cur {
        all.push_str(": ");
        all.push_str(&c.to_string());
        last = Some(c.to_string());
        cur = c.source();
    }
    match known(&all) {
        Some(k) => k.to_string(),
        // Unknown: the innermost cause says most, without the library's wrapping.
        None => cause(&last.filter(|l| !l.is_empty()).unwrap_or_else(|| e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_errors_in_plain_words() {
        // (The tests run in English: `t` gives the text back.)
        assert_eq!(cause("Network is unreachable (os error 101)"), "No network connection");
        assert_eq!(cause("Connection refused (os error 111)"), "The server refused the connection");
        assert_eq!(cause("No route to host (os error 113)"), "The server didn't answer");
        assert_eq!(cause("Connection timed out (os error 110)"), "The server didn't answer");
        assert_eq!(cause("Connection reset by peer (os error 104)"), "The connection was interrupted");
        assert_eq!(cause("Broken pipe (os error 32)"), "The connection was interrupted");
        assert_eq!(cause("No such file or directory (os error 2)"), "The file or folder doesn't exist");
        assert_eq!(cause("Permission denied (os error 13)"), "No permission to read or write there");
        assert_eq!(cause("No space left on device (os error 28)"), "There's no space left");
        assert_eq!(cause("Address already in use (os error 98)"), "The port is already in use");
        // The whole chain of a request that failed, as the library words it.
        assert_eq!(cause("error sending request for url (https://nas.example.org/api): client error (Connect): tcp connect error: Connection refused (os error 111)"), "The server refused the connection");
        assert_eq!(cause("error sending request for url (https://nas.example.org/api): client error (Connect): dns error: failed to lookup address information: Name does not resolve"), "The server's name wasn't found");
        assert_eq!(cause("error sending request: operation timed out"), "The server didn't answer");
        assert_eq!(cause("deadline has elapsed"), "The server didn't answer");
        assert_eq!(cause("connection closed before message completed"), "The connection was interrupted");
        // Unknown: only what a programmer reads goes.
        assert_eq!(cause("Is a directory (os error 21)"), "Is a directory");
        assert_eq!(cause("error decoding response body for url (https://nas.example.org/x)"), "error decoding response body");
        assert_eq!(cause("certificate has expired"), "certificate has expired");
        assert_eq!(cause("odd (os error x)"), "odd");
        assert_eq!(cause(""), "");
        // The app's own words in front stay.
        assert_eq!(tail("Reading failed: Permission denied (os error 13)"), "Reading failed: No permission to read or write there");
        assert_eq!(tail("Reading failed: Is a directory (os error 21)"), "Reading failed: Is a directory");
        assert_eq!(tail("Connection refused (os error 111)"), "The server refused the connection");
        assert_eq!(tail("Nothing to say"), "Nothing to say");
    }

    #[test]
    fn from_an_error_value() {
        let io = std::io::Error::from_raw_os_error(111);
        assert_eq!(error(&io), "The server refused the connection");
        let io = std::io::Error::other("something else");
        assert_eq!(error(&io), "something else");
    }
}
