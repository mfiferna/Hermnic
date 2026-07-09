//! A parsed proxy request head. For `RequestKind::Http`, `rewritten_head` is the complete
//! head to send to the origin: origin-form request line, Proxy-Connection/Connection
//! stripped, "Connection: close" appended, terminated by a blank line. Empty for Connect.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    Connect,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRequest {
    pub kind: RequestKind,
    pub host: String,
    pub port: u16,
    pub rewritten_head: String,
}

impl ProxyRequest {
    /// Parses a request head (everything before the blank line, without the trailing CRLFCRLF).
    pub fn parse(head: &str) -> Result<ProxyRequest, String> {
        let lines: Vec<&str> = head.split("\r\n").collect();
        let parts: Vec<&str> = lines[0].split(' ').collect();
        if parts.len() != 3 {
            return Err(format!("Malformed request line: '{}'", lines[0]));
        }
        let (method, target, version) = (parts[0], parts[1], parts[2]);

        if method == "CONNECT" {
            // [v6]:port — brackets are only legal around IPv6 literals.
            if let Some(stripped) = target.strip_prefix('[') {
                let parsed = stripped.split_once(']').and_then(|(literal, rest)| {
                    let port = rest.strip_prefix(':')?.parse::<u16>().ok()?;
                    literal.parse::<std::net::Ipv6Addr>().ok().map(|_| (literal, port))
                });
                return match parsed {
                    Some((literal, port)) => Ok(ProxyRequest {
                        kind: RequestKind::Connect,
                        host: literal.to_string(),
                        port,
                        rewritten_head: String::new(),
                    }),
                    None => Err(format!("Unsupported CONNECT target: '{target}'")),
                };
            }
            let colon = target.rfind(':');
            let port = colon
                .filter(|&c| c > 0)
                .and_then(|c| target[c + 1..].parse::<u16>().ok());
            return match (colon, port) {
                (Some(colon), Some(port)) => Ok(ProxyRequest {
                    kind: RequestKind::Connect,
                    host: target[..colon].to_string(),
                    port,
                    rewritten_head: String::new(),
                }),
                _ => Err(format!("Unsupported CONNECT target: '{target}'")),
            };
        }

        let (host, port, path_and_query) = parse_absolute_http_uri(target)
            .ok_or_else(|| format!("Expected an absolute http:// URI, got '{target}'"))?;

        let mut head_out = String::new();
        head_out.push_str(method);
        head_out.push(' ');
        head_out.push_str(if path_and_query.is_empty() { "/" } else { &path_and_query });
        head_out.push(' ');
        head_out.push_str(version);
        head_out.push_str("\r\n");
        for line in &lines[1..] {
            if line.is_empty() {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("proxy-connection:") || lower.starts_with("connection:") {
                continue;
            }
            head_out.push_str(line);
            head_out.push_str("\r\n");
        }
        // One request per upstream connection: the origin closes after responding, which ends the
        // tunnel. Browsers reuse a proxy connection for *different* hosts, which raw tunneling
        // cannot support, so keep-alive must not survive past the first request.
        head_out.push_str("Connection: close\r\n\r\n");
        Ok(ProxyRequest {
            kind: RequestKind::Http,
            host,
            port,
            rewritten_head: head_out,
        })
    }
}

/// Minimal absolute `http://` URI parse: returns (host, port, path-and-query).
/// Rejects other schemes and empty hosts. IPv6 bracket hosts yield the bare literal
/// (no brackets), which the resolver passes through as an IP literal.
fn parse_absolute_http_uri(target: &str) -> Option<(String, u16, String)> {
    let rest = target.strip_prefix("http://")?;
    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(idx) if rest.as_bytes()[idx] == b'?' => (&rest[..idx], format!("/{}", &rest[idx..])),
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return None;
    }
    // Strip userinfo if present (rare for proxies, but Uri accepted it).
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        // [v6]:port or [v6]
        let close = stripped.find(']')?;
        let host = &stripped[..close];
        let port = match stripped[close + 1..].strip_prefix(':') {
            Some(p) => p.parse::<u16>().ok()?,
            None if stripped[close + 1..].is_empty() => 80,
            None => return None,
        };
        (host.to_string(), port)
    } else if let Some(colon) = authority.rfind(':') {
        let port = authority[colon + 1..].parse::<u16>().ok()?;
        (authority[..colon].to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() {
        return None;
    }
    Some((host, port, path_and_query))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connect_request() {
        let head = "CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443";
        let req = ProxyRequest::parse(head).unwrap();
        assert_eq!(RequestKind::Connect, req.kind);
        assert_eq!("example.com", req.host);
        assert_eq!(443, req.port);
        assert_eq!("", req.rewritten_head);
    }

    #[test]
    fn rewrites_absolute_http_request_to_origin_form() {
        let head = "GET http://example.com/a/b?q=1 HTTP/1.1\r\nHost: example.com\r\nProxy-Connection: keep-alive\r\nAccept: */*";
        let req = ProxyRequest::parse(head).unwrap();
        assert_eq!(RequestKind::Http, req.kind);
        assert_eq!("example.com", req.host);
        assert_eq!(80, req.port);
        assert!(req.rewritten_head.starts_with("GET /a/b?q=1 HTTP/1.1\r\n"));
        assert!(req.rewritten_head.contains("Accept: */*\r\n"));
        assert!(!req.rewritten_head.contains("Proxy-Connection"));
        assert!(req.rewritten_head.contains("Connection: close\r\n"));
        assert!(req.rewritten_head.ends_with("\r\n\r\n"));
    }

    #[test]
    fn uses_explicit_port_and_defaults_empty_path_to_slash() {
        let head = "GET http://example.com:8080 HTTP/1.1\r\nHost: example.com:8080";
        let req = ProxyRequest::parse(head).unwrap();
        assert_eq!(8080, req.port);
        assert!(req.rewritten_head.starts_with("GET / HTTP/1.1\r\n"));
    }

    #[test]
    fn replaces_existing_connection_header_with_close() {
        let head = "GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\nConnection: keep-alive";
        let req = ProxyRequest::parse(head).unwrap();
        let occurrences = req.rewritten_head.matches("Connection:").count();
        assert_eq!(1, occurrences);
        assert!(req.rewritten_head.contains("Connection: close\r\n"));
    }

    #[test]
    fn rejects_origin_form_request() {
        assert!(ProxyRequest::parse("GET / HTTP/1.1\r\nHost: x").is_err());
    }

    #[test]
    fn rejects_garbage() {
        assert!(ProxyRequest::parse("garbage").is_err());
    }

    #[test]
    fn parses_ipv6_connect_target() {
        let request = ProxyRequest::parse("CONNECT [2001:db8::1]:443 HTTP/1.1").unwrap();
        assert_eq!(RequestKind::Connect, request.kind);
        assert_eq!("2001:db8::1", request.host);
        assert_eq!(443, request.port);
    }

    #[test]
    fn rejects_bracketed_connect_target_without_port_or_with_bad_literal() {
        assert!(ProxyRequest::parse("CONNECT [2001:db8::1] HTTP/1.1").is_err());
        assert!(ProxyRequest::parse("CONNECT [not-an-ip]:443 HTTP/1.1").is_err());
    }

    #[test]
    fn parses_ipv6_absolute_http_uri() {
        let request = ProxyRequest::parse("GET http://[2001:db8::2]:8080/x HTTP/1.1\r\nHost: h").unwrap();
        assert_eq!(RequestKind::Http, request.kind);
        assert_eq!("2001:db8::2", request.host);
        assert_eq!(8080, request.port);
        assert!(request.rewritten_head.starts_with("GET /x HTTP/1.1\r\n"));
    }
}
