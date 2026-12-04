//! Bundled pi-ai provider metadata for dsh's built-in routes.
//!
//! The app cannot read the installed pi-ai package at runtime, so the default
//! wire protocol, base URL and authentication shape of every catalog route are
//! compiled in from `resources/dsh_provider_catalog.json`. The resource is
//! generated from `@earendil-works/pi-ai`'s `dist/providers/data/*.json`; see
//! `scripts/generate-dsh-provider-resources.mjs`.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

const DSH_PROVIDER_CATALOG_JSON: &str =
    include_str!("../../../resources/dsh_provider_catalog.json");

/// How a catalog route authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DshProviderAuthKind {
    /// The route reads the API key this app stores in `.credentials.yaml`.
    ApiKey,
    /// The route accepts the stored key but also needs provider-specific
    /// environment values (project, location, account id, region, ...).
    ExtraEnv,
    /// The route only offers an account login and ignores stored API keys.
    OauthOnly,
}

/// One built-in route's default endpoint and auth facts.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DshProviderCatalogEntry {
    pub api: String,
    #[serde(default)]
    pub base_url: String,
    pub auth: DshProviderAuthKind,
}

type Catalog = HashMap<String, DshProviderCatalogEntry>;

/// One catalog route's metadata, or `None` for a custom route.
pub fn catalog_entry(provider: &str) -> Option<&'static DshProviderCatalogEntry> {
    catalog().get(provider)
}

/// Every catalog route keyed by route id.
pub fn catalog_keys() -> impl Iterator<Item = &'static String> {
    catalog().keys()
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str::<Catalog>(DSH_PROVIDER_CATALOG_JSON).unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::dsh::constants::DSH_BUILTIN_PROVIDERS;

    #[test]
    fn catalog_covers_every_builtin_provider() {
        let expected: Vec<&str> = DSH_BUILTIN_PROVIDERS.iter().map(|(key, _)| *key).collect();
        let actual: Vec<&str> = catalog_keys().map(String::as_str).collect();
        assert_eq!(actual.len(), expected.len());
        for key in expected {
            assert!(
                catalog_entry(key).is_some(),
                "missing catalog entry for {key}"
            );
        }
    }

    #[test]
    fn google_keeps_its_native_protocol_and_endpoint() {
        let google = catalog_entry("google").expect("google catalog entry");
        assert_eq!(google.api, "google-generative-ai");
        assert_eq!(
            google.base_url,
            "https://generativelanguage.googleapis.com/v1beta"
        );
        assert_eq!(google.auth, DshProviderAuthKind::ApiKey);
    }

    #[test]
    fn oauth_only_routes_are_marked() {
        assert_eq!(
            catalog_entry("openai-codex").map(|entry| entry.auth),
            Some(DshProviderAuthKind::OauthOnly)
        );
        assert_eq!(
            catalog_entry("google-vertex").map(|entry| entry.auth),
            Some(DshProviderAuthKind::ExtraEnv)
        );
    }
}
