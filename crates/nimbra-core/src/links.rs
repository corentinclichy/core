//! Links to an email, as Apple Mail's `message://` links are: `nimbra://message/` and the
//! email's Message-ID (RFC 5322), percent-encoded. The Message-ID is written into the email
//! itself, so a link holds in every app and on every device, whichever folder the email
//! has moved to; `docs/links.md` says how one is found again.
//!
//! A link only ever names an email: what an app does with it is open it, never act on it,
//! so a link made by anyone can at most show someone their own mail.

/// The links' scheme.
pub const SCHEME: &str = "nimbra";

/// The longest Message-ID taken, in bytes: a header line's most (RFC 5322, 998), as
/// `mail::is_message_id` takes it.
pub const MESSAGE_ID_MOST: usize = 998;

/// The longest link read: a Message-ID of the most, every byte percent-encoded, and the
/// rest of the link.
pub const LINK_MOST: usize = 3 * MESSAGE_ID_MOST + 32;

/// What a link names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// An email, by its Message-ID (`normalize_message_id`'s form: in angle brackets).
    Message(String),
}

/// A Message-ID as links and the index keep it (`mail::normal_message_id`): trimmed, in
/// angle brackets, or `None` when it is not one.
pub fn normalize_message_id(raw: &str) -> Option<String> {
    crate::mail::normal_message_id(raw)
}

/// The link to the email with this Message-ID, or `None` when it is not one
/// (`normalize_message_id`).
pub fn message_link(message_id: &str) -> Option<String> {
    let id = normalize_message_id(message_id)?;
    Some(format!("{SCHEME}://message/{}", encode(&id)))
}

/// What `link` names, or `None` when it is not a Nimbra link this version understands:
/// another scheme, another kind, too long, or a Message-ID that is not one. The scheme is
/// read in any case, and `nimbra:message/` is taken as well as `nimbra://message/`.
pub fn parse(link: &str) -> Option<Link> {
    let link = link.trim();
    if link.len() > LINK_MOST {
        return None;
    }
    let (scheme, rest) = link.split_once(':')?;
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (kind, value) = rest.split_once('/')?;
    if !kind.eq_ignore_ascii_case("message") {
        return None;
    }
    normalize_message_id(&decode(value)?).map(Link::Message)
}

/// Whether `text` is a Nimbra link at all (its scheme), understood or not.
pub fn is_link(text: &str) -> bool {
    text.trim()
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(SCHEME))
}

/// Percent-encodes all but letters, digits, `-._~` and `@` (which a path may hold as is,
/// and which keeps a Message-ID readable).
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'@') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Undoes `encode` (and any other percent-encoding); `None` for a broken escape or bytes
/// that are not UTF-8.
fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_id_is_kept_in_angle_brackets() {
        let id = Some("<CAF1@mail.gmail.com>".to_string());
        assert_eq!(normalize_message_id("<CAF1@mail.gmail.com>"), id);
        assert_eq!(normalize_message_id("  CAF1@mail.gmail.com \r\n"), id);
        for bad in ["", "<>", "  ", "<a b@x>", "a\tb", "<a\u{7}@x>", "<<a@x>>"] {
            assert_eq!(normalize_message_id(bad), None, "{bad:?}");
        }
        assert_eq!(normalize_message_id(&"a".repeat(MESSAGE_ID_MOST - 1)), None);
        assert!(normalize_message_id(&"a".repeat(MESSAGE_ID_MOST - 2)).is_some());
        assert_eq!(
            normalize_message_id("< spaced@x >"),
            Some("<spaced@x>".into())
        );
    }

    #[test]
    fn a_link_names_the_message_it_was_made_for() {
        let link = message_link("<CAF1+x/y%z=\"q\"@mail.gmail.com>").unwrap();
        assert_eq!(
            link,
            "nimbra://message/%3CCAF1%2Bx%2Fy%25z%3D%22q%22@mail.gmail.com%3E"
        );
        assert_eq!(
            parse(&link),
            Some(Link::Message("<CAF1+x/y%z=\"q\"@mail.gmail.com>".into()))
        );
        // Only what a header can hold as ASCII (`mail::is_message_id`), as the index
        // keeps them.
        assert_eq!(message_link("<grüße@exämple.org>"), None);
        assert_eq!(parse("nimbra://message/%3Cgr%C3%BC%C3%9Fe@x%3E"), None);
    }

    #[test]
    fn links_are_read_as_people_write_them() {
        let id = Some(Link::Message("<1@x>".into()));
        for link in [
            "nimbra://message/%3C1@x%3E",
            "NIMBRA://Message/%3c1@x%3e",
            "nimbra:message/%3C1@x%3E",
            "nimbra://message/1@x",
            "  nimbra://message/%3C1%40x%3E \n",
        ] {
            assert_eq!(parse(link), id, "{link}");
        }
        for link in [
            "mailto:a@x",
            "message://%3C1@x%3E",
            "nimbra://notification?id=1",
            "nimbra://thread/1",
            "nimbra://message/",
            "nimbra://message/%3C1@x%3",
            "nimbra://message/%ZZ",
            "nimbra://message/%FF%FE",
            "nimbra://message/a%20b",
        ] {
            assert_eq!(parse(link), None, "{link}");
        }
        let long = format!("nimbra://message/{}", "a".repeat(LINK_MOST));
        assert_eq!(parse(&long), None);
        assert!(is_link("Nimbra://anything") && !is_link("mailto:a@x"));
    }
}
