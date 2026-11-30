//! What the Fetch standard does with a request's method (Fetch §2.2.1 "Methods"), which decides what the generated client can send.

/// The methods Fetch refuses to send ("forbidden method"); it compares them ignoring case.
const FORBIDDEN: [&str; 3] = ["CONNECT", "TRACE", "TRACK"];

/// The methods Fetch uppercases before sending ("normalize a method"); it matches them ignoring case.
const NORMALIZED: [&str; 6] = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"];

/// Whether Fetch refuses to send `method`, in any capitalization.
pub(crate) fn is_forbidden(method: &str) -> bool {
    FORBIDDEN
        .iter()
        .any(|forbidden| method.eq_ignore_ascii_case(forbidden))
}

/// The spelling Fetch sends `method` with when it normalizes it, or `None` when Fetch sends it exactly as written.
pub(crate) fn normalized(method: &str) -> Option<&'static str> {
    NORMALIZED
        .iter()
        .copied()
        .find(|normalized| method.eq_ignore_ascii_case(normalized))
}

#[cfg(test)]
mod tests {
    use super::{is_forbidden, normalized};

    #[test]
    fn only_the_six_normalized_methods_are_uppercased() {
        for (method, sent) in [
            ("post", "POST"),
            ("Get", "GET"),
            ("DELETE", "DELETE"),
            ("oPtIoNs", "OPTIONS"),
            ("head", "HEAD"),
            ("put", "PUT"),
        ] {
            assert_eq!(normalized(method), Some(sent), "{method}");
        }
        for method in ["patch", "PATCH", "query", "trace", "copy", "posts"] {
            assert_eq!(normalized(method), None, "{method}");
        }
    }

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
