//! Shared GitHub mirror URL normalization and rewriting helpers.
//!
//! Used by the desktop updater and by plugin/Bun downloads in every build.

/// Normalize and validate an update GitHub mirror URL.
///
/// Empty input means direct GitHub. Release builds of `tauri-plugin-updater`
/// require `https://` endpoints, so non-HTTPS schemes are rejected upfront.
pub(crate) fn normalize_update_github_mirror(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };

    let validation_target = candidate
        .replace("{encodedUrl}", "https://github.com/")
        .replace("{url}", "https://github.com/");
    let parsed = url::Url::parse(&validation_target)
        .map_err(|_| format!("Invalid update mirror URL: {trimmed}"))?;
    if parsed.scheme() != "https" {
        return Err("Update mirror URL must use https://".to_string());
    }
    if parsed.host_str().is_none() {
        return Err(format!("Invalid update mirror URL: {trimmed}"));
    }

    if candidate.contains("{url}")
        || candidate.contains("{encodedUrl}")
        || is_query_prefix_mirror(&candidate)
    {
        return Ok(candidate);
    }

    Ok(candidate.trim_end_matches('/').to_string())
}

/// Apply a normalized GitHub mirror base/template to a target GitHub URL.
pub(crate) fn apply_update_github_mirror(target: &str, mirror: &str) -> String {
    let base = mirror.trim();
    if base.is_empty() {
        return target.to_string();
    }
    if base.contains("{encodedUrl}") {
        return base.replace("{encodedUrl}", &percent_encode_url_component(target));
    }
    if base.contains("{url}") {
        return base.replace("{url}", target);
    }
    let normalized_base = base.trim_end_matches('/');
    if target == normalized_base || target.starts_with(&format!("{normalized_base}/")) {
        return target.to_string();
    }
    if is_query_prefix_mirror(base) {
        return format!("{base}{}", percent_encode_url_component(target));
    }
    format!("{normalized_base}/{target}")
}

fn is_query_prefix_mirror(mirror: &str) -> bool {
    mirror.contains('?') && mirror.ends_with('=')
}

fn percent_encode_url_component(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        let allowed = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if allowed {
            output.push(byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}
