//! What the Fetch standard does with a request's method (Fetch §2.2.1 "Methods"), which decides what the generated client can send.

/// The methods Fetch refuses to send ("forbidden method"); it compares them ignoring case.
const FORBIDDEN: [&str; 3] = ["CONNECT", "TRACE", "TRACK"];

/// Whether Fetch refuses to send `method`, in any capitalization.
pub(crate) fn is_forbidden(method: &str) -> bool {
    FORBIDDEN
        .iter()
        .any(|forbidden| method.eq_ignore_ascii_case(forbidden))
}

#[cfg(test)]
mod tests {
    use super::is_forbidden;

    #[test]
    fn forbidden_methods_match_in_any_capitalization() {
        for method in ["CONNECT", "connect", "Trace", "trace", "TRACK", "tRaCk"] {
            assert!(is_forbidden(method), "{method}");
        }
        for method in ["GET", "PATCH", "QUERY", "TRACES", "CONNECTS", ""] {
            assert!(!is_forbidden(method), "{method}");
        }
    }
}
