use super::types::GatewayCliKey;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyGatewayPaths {
    root: PathBuf,
}

impl ProxyGatewayPaths {
    pub fn new(app_data_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: app_data_dir.into().join("proxy-gateway"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The app data directory this gateway root was derived from. Plugin
    /// paths are rooted at app data, not at the gateway subdirectory.
    pub fn app_data_dir(&self) -> &Path {
        self.root.parent().unwrap_or(&self.root)
    }

    pub fn cli_proxy_dir(&self, cli_key: GatewayCliKey) -> PathBuf {
        self.root.join("cli-proxy").join(cli_key.as_str())
    }

    pub fn manifest_path(&self, cli_key: GatewayCliKey) -> PathBuf {
        self.cli_proxy_dir(cli_key).join("manifest.json")
    }

    /// Draft aggregate selection shown while aggregate mode is not engaged.
    /// Lives beside the manifest because both describe the same CLI's aggregate
    /// configuration, but stays a separate file: manifest.json is the enabled
    /// takeover's source of truth (backups, mode, managed files) and must never
    /// be rewritten by draft edits.
    pub fn aggregate_draft_path(&self, cli_key: GatewayCliKey) -> PathBuf {
        self.cli_proxy_dir(cli_key).join("aggregate-draft.json")
    }

    pub fn backup_dir(&self, cli_key: GatewayCliKey) -> PathBuf {
        self.cli_proxy_dir(cli_key).join("backups")
    }

    /// `<root>/agent-cli/<id>` — plugin CLI manifests and backups. The id is
    /// sanitised again here even though callers validate it, so a malformed
    /// record can never escape the directory.
    pub fn agent_cli_dir(&self, agent_id: &str) -> PathBuf {
        let safe: String = agent_id
            .chars()
            .filter(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || *character == '_'
                    || *character == '-'
            })
            .collect();
        self.root.join("agent-cli").join(safe)
    }

    pub fn model_health_path(&self) -> PathBuf {
        self.root.join("state").join("model-health.json")
    }

    /// 32-byte HMAC key for deterministic privacy placeholders. Persisting it
    /// keeps a redacted value's placeholder stable across Gateway restarts.
    pub fn privacy_key_path(&self) -> PathBuf {
        self.root.join("state").join("privacy-key")
    }

    /// Downloaded local privacy model files and the extracted ONNX Runtime.
    pub fn privacy_models_dir(&self) -> PathBuf {
        self.root.join("privacy-models")
    }

    pub fn request_log_root(&self) -> PathBuf {
        self.root.join("request-logs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_paths_are_cli_scoped() {
        let paths = ProxyGatewayPaths::new(PathBuf::from("app-data"));

        assert_eq!(
            paths.manifest_path(GatewayCliKey::Claude),
            PathBuf::from("app-data")
                .join("proxy-gateway")
                .join("cli-proxy")
                .join("claude")
                .join("manifest.json")
        );
        assert_eq!(
            paths.manifest_path(GatewayCliKey::Codex),
            PathBuf::from("app-data")
                .join("proxy-gateway")
                .join("cli-proxy")
                .join("codex")
                .join("manifest.json")
        );
        assert_eq!(
            paths.manifest_path(GatewayCliKey::Gemini),
            PathBuf::from("app-data")
                .join("proxy-gateway")
                .join("cli-proxy")
                .join("gemini")
                .join("manifest.json")
        );
    }

    #[test]
    fn app_data_dir_is_the_parent_of_the_gateway_root() {
        let paths = ProxyGatewayPaths::new(PathBuf::from("app-data"));

        assert_eq!(paths.app_data_dir(), Path::new("app-data"));
        assert_eq!(paths.app_data_dir(), paths.root().parent().unwrap());
    }

    #[test]
    fn privacy_models_dir_lives_under_the_gateway_root() {
        let paths = ProxyGatewayPaths::new(PathBuf::from("app-data"));

        assert_eq!(
            paths.privacy_models_dir(),
            PathBuf::from("app-data")
                .join("proxy-gateway")
                .join("privacy-models")
        );
    }

    #[test]
    fn aggregate_draft_paths_sit_next_to_the_manifest() {
        let paths = ProxyGatewayPaths::new(PathBuf::from("app-data"));

        assert_eq!(
            paths.aggregate_draft_path(GatewayCliKey::Codex),
            paths
                .manifest_path(GatewayCliKey::Codex)
                .with_file_name("aggregate-draft.json")
        );
    }
}
