//! Wildcard domain names: `*.example.com` serves every name one label below
//! `example.com`, matching what a `*.example.com` certificate covers and what
//! StartTunnel's SNI demux routes.

use imbl_value::InternedString;

/// The wildcard name a wildcard host registers for its domain.
pub fn wildcard_of(domain: &str) -> InternedString {
    InternedString::from_display(&format_args!("*.{domain}"))
}

/// The wildcard name that serves a name, where one could. `None` for a
/// single-label name or one that is itself a wildcard.
pub fn covering_wildcard(name: &str) -> Option<InternedString> {
    if name.starts_with("*.") {
        return None;
    }
    let (_, parent) = name.split_once('.')?;
    (!parent.is_empty()).then(|| wildcard_of(parent))
}

/// Whether a wildcard host's domain serves a name of another host.
pub fn covers(domain: &str, name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(label, parent)| !label.is_empty() && label != "*" && parent == domain)
}

/// Whether a name is valid as a service interface subdomain: one or more
/// lowercase LDH labels.
pub fn is_valid_subdomain(subdomain: &str) -> bool {
    !subdomain.is_empty()
        && subdomain.len() <= 253
        && subdomain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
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
    fn subdomains_are_lowercase_ldh_labels() {
        for ok in ["app", "a.b", "x-1", "0"] {
            assert!(is_valid_subdomain(ok), "{ok}");
        }
        for bad in ["", "App", "a..b", ".a", "a.", "-a", "a-", "*", "a_b", "a/b"] {
            assert!(!is_valid_subdomain(bad), "{bad}");
        }
    }
}
