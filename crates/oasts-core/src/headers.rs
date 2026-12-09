/// Whether Fetch forbids script-controlled requests from setting this header name.
pub(crate) fn forbidden_request_header_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("proxy-")
        || lower.starts_with("sec-")
        || matches!(
            lower.as_str(),
            "accept-charset"
                | "accept-encoding"
                | "access-control-request-headers"
                | "access-control-request-method"
                | "connection"
                | "content-length"
                | "cookie"
                | "cookie2"
                | "date"
                | "dnt"
                | "expect"
                | "host"
                | "keep-alive"
                | "origin"
                | "referer"
                | "set-cookie"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "via"
        )
}

/// Whether a mocked response must not carry this header from a resolver, because it frames the body: the kernel and Fetch write the body's framing themselves, and MSW's fetch interceptor decompresses any mocked body whose `content-encoding` is not empty.
/// `Set-Cookie` is not among them, because MSW's `HttpResponse` carries it.
pub(crate) fn mocked_response_framing_header_name(name: &str) -> bool {
    ["content-encoding", "content-length", "transfer-encoding"]
        .iter()
        .any(|framing| name.eq_ignore_ascii_case(framing))
}
