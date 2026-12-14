pub(crate) fn encode_url_path_segment(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}


const MAX_BROWSER_URL_LEN: usize = 2048;

/// Normalise user input into an absolute `http`/`https` URL.
///
/// Shared by the desktop mini browser and plugin manifest validation; a bare
/// `relay.example.com/console` gets an `https://` prefix while non-web schemes
/// (`javascript:`, `file:`, `data:`) are rejected.
pub fn normalise_browser_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a URL to open".to_string());
    }
    if trimmed.len() > MAX_BROWSER_URL_LEN {
        return Err("That URL is too long".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("That URL contains control characters".to_string());
    }
    let has_scheme = trimmed.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
    });
    let candidate = if has_scheme {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&candidate).map_err(|error| format!("Invalid URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Only http and https addresses can be opened".to_string());
    }
    if parsed.host_str().is_none() {
        return Err("That URL is missing a host".to_string());
    }
    Ok(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_reserved_and_utf8_bytes_but_preserves_unreserved_characters() {
        assert_eq!(
            encode_url_path_segment("models/gemini 2.5-测试"),
            "models%2Fgemini%202.5-%E6%B5%8B%E8%AF%95"
        );
        assert_eq!(encode_url_path_segment("a-z_A.Z~09"), "a-z_A.Z~09");
    }
}
