//! Wildcard domain names: `*.example.com` serves every name one label below
//! `example.com`, matching what a `*.example.com` certificate covers and what
//! StartTunnel's SNI demux routes.

use imbl_value::InternedString;

/// Whether a configured domain is literal rather than a wildcard pattern.
pub(super) fn is_literal(domain: &str) -> bool {
    !domain.contains('*')
}

/// The wildcard name a wildcard host registers for its domain.
pub fn wildcard_of(domain: &str) -> InternedString {
    InternedString::from_display(&format_args!("*.{domain}"))
}

/// The base domain whose wildcard serves this name.
pub fn parent_domain(name: &str) -> Option<&str> {
    let (label, parent) = name.split_once('.')?;
    (!label.is_empty() && label != "*" && !parent.is_empty()).then_some(parent)
}

/// The wildcard name that serves a name, where one could.
pub fn covering_wildcard(name: &str) -> Option<InternedString> {
    parent_domain(name).map(wildcard_of)
}

/// Whether a wildcard host's domain serves a name of another host.
pub fn covers(domain: &str, name: &str) -> bool {
    parent_domain(name) == Some(domain)
}

/// Whether the subdomain fits within a one-label wildcard.
pub fn is_valid_subdomain(subdomain: &str) -> bool {
    !subdomain.is_empty()
        && subdomain.len() <= 63
        && !subdomain.starts_with('-')
        && !subdomain.ends_with('-')
        && subdomain
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wildcard_serves_one_label_below_its_domain() {
        assert_eq!(
            covering_wildcard("a.example.com").as_deref(),
            Some("*.example.com")
        );
        assert_eq!(
            covering_wildcard("a.b.example.com").as_deref(),
            Some("*.b.example.com")
        );
        assert_eq!(covering_wildcard("localhost"), None);
        assert_eq!(covering_wildcard("*.example.com"), None);

        assert!(covers("example.com", "a.example.com"));
        assert!(!covers("example.com", "example.com"));
        assert!(!covers("example.com", "a.b.example.com"));
        assert!(!covers("example.com", "*.example.com"));
        assert!(!covers("example.com", "aexample.com"));
    }

    #[test]
    fn subdomains_are_single_lowercase_ldh_labels() {
        for ok in ["app", "x-1", "0", &"a".repeat(63)] {
            assert!(is_valid_subdomain(ok), "{ok}");
        }
        for bad in [
            "",
            "App",
            "a.b",
            "-a",
            "a-",
            "*",
            "a_b",
            "a/b",
            &"a".repeat(64),
        ] {
            assert!(!is_valid_subdomain(bad), "{bad}");
        }
    }
}
