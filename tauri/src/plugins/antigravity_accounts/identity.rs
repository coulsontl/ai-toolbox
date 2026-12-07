//! Local-only identity recognition for Antigravity sign-ins.
//!
//! Nothing here talks to Google: the `id_token` was minted by `agy` itself, so
//! the payload is only decoded (never verified) to learn which account a
//! credential belongs to.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Claims worth keeping from an `id_token` payload. Every field is optional:
/// `agy` 1.5+ often stores only `id_token_email`, and older rotated tokens may
/// not carry a name.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityClaims {
    pub sub: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
}

fn normalize_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Decode the JWT payload (base64url, no signature verification).
///
/// Returns `None` when the token is malformed or its payload is not a JSON
/// object; a payload without `sub` is still valid for display purposes.
pub fn identity_from_id_token(id_token: &str) -> Option<IdentityClaims> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let mut claims: IdentityClaims = serde_json::from_slice(&bytes).ok()?;
    claims.sub = normalize_text(claims.sub);
    claims.email = normalize_text(claims.email);
    claims.name = normalize_text(claims.name);
    Some(claims)
}

/// Claims carried by the credential's `id_token`, if any.
pub fn identity_claims(credential: &Value) -> Option<IdentityClaims> {
    credential
        .get("id_token")
        .and_then(Value::as_str)
        .and_then(identity_from_id_token)
}

/// The email `agy` recorded for this credential.
///
/// `id_token_email` (agy 1.5+) wins; otherwise fall back to the `id_token`
/// payload and finally to a top-level `email` field.
pub fn live_email(credential: &Value) -> Option<String> {
    normalize_text(
        credential
            .get("id_token_email")
            .and_then(Value::as_str)
            .map(str::to_string),
    )
    .or_else(|| identity_claims(credential).and_then(|claims| claims.email))
    .or_else(|| {
        normalize_text(
            credential
                .get("email")
                .and_then(Value::as_str)
                .map(str::to_string),
        )
    })
}

/// Stable id for an account first seen without a Google `sub`.
pub fn email_account_id(email: &str) -> String {
    format!("email:{}", email.trim().to_ascii_lowercase())
}

/// Non-empty refresh token stored under `token.refresh_token`.
pub fn refresh_token(credential: &Value) -> Option<&str> {
    credential
        .pointer("/token/refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

/// Non-empty access token stored under `token.access_token`.
pub fn access_token(credential: &Value) -> Option<&str> {
    credential
        .pointer("/token/access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

/// `agy` 1.5's `/logout` leaves a metadata-only JSON blob (for example
/// `writer_id` / `auth_method`) behind. Such a blob is "not signed in", not an
/// unmanaged login worth stashing.
pub fn is_logged_out_metadata(credential: &Value) -> bool {
    if !credential.is_object() {
        return false;
    }
    if refresh_token(credential).is_some() || access_token(credential).is_some() {
        return false;
    }
    match credential.get("token") {
        None | Some(Value::Null) => true,
        Some(Value::Object(map)) => map.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fake_id_token(claims: Value) -> String {
        format!(
            "e30.{}.sig",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap())
        )
    }

    #[test]
    fn decodes_id_token_claims_without_verifying_signature() {
        let token = fake_id_token(json!({
            "sub": "123",
            "email": "a@example.com",
            "name": "Alice",
        }));
        let claims = identity_from_id_token(&token).unwrap();
        assert_eq!(claims.sub.as_deref(), Some("123"));
        assert_eq!(claims.email.as_deref(), Some("a@example.com"));
        assert_eq!(claims.name.as_deref(), Some("Alice"));

        // Missing sub still decodes (agy 1.5 credentials carry only the email).
        let claims = identity_from_id_token(&fake_id_token(json!({"email": "a@example.com"})))
            .unwrap();
        assert!(claims.sub.is_none());
        assert_eq!(claims.email.as_deref(), Some("a@example.com"));

        assert!(identity_from_id_token("garbage").is_none());
        assert!(identity_from_id_token("e30.not-base64!.sig").is_none());
    }

    #[test]
    fn live_email_prefers_id_token_email_then_id_token_then_top_level() {
        let token = fake_id_token(json!({"email": "token@example.com"}));
        assert_eq!(
            live_email(&json!({
                "id_token_email": "  newer@example.com ",
                "id_token": token,
                "email": "top@example.com"
            })),
            Some("newer@example.com".to_string())
        );
        assert_eq!(
            live_email(&json!({"id_token": fake_id_token(json!({"email": "token@example.com"}))})),
            Some("token@example.com".to_string())
        );
        assert_eq!(
            live_email(&json!({"email": "top@example.com"})),
            Some("top@example.com".to_string())
        );
        assert!(live_email(&json!({"id_token_email": "  "})).is_none());
    }

    #[test]
    fn recognizes_logout_metadata_but_not_credentials() {
        for logged_out in [
            json!({"writer_id": "1.5.2", "auth_method": "consumer"}),
            json!({"token": null}),
            json!({"token": {}}),
        ] {
            assert!(is_logged_out_metadata(&logged_out), "{logged_out}");
        }
        for signed_in in [
            json!({"token": {"refresh_token": "r"}}),
            json!({"token": {"access_token": "a"}}),
            json!({"token": {"refresh_token": ""}, "extra": true}),
        ] {
            assert!(!is_logged_out_metadata(&signed_in), "{signed_in}");
        }
        // Unknown non-object `token` shapes are not logout metadata.
        assert!(!is_logged_out_metadata(&json!({"token": []})));
        assert!(!is_logged_out_metadata(&json!([])));
    }

    #[test]
    fn email_account_ids_ignore_case_and_whitespace() {
        assert_eq!(
            email_account_id(" Alice@Example.com "),
            "email:alice@example.com"
        );
    }
}
