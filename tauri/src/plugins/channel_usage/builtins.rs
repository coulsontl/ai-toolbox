//! Curated built-in usage adapters.
//!
//! Each adapter has a small request builder and a pure response parser so
//! parsers stay unit-testable without network access.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;

use super::http::{
    host_matches_domain, is_https_url, url_host, url_origin, HttpReply, UsageError,
    UsageRequestSpec,
};
use super::types::{ChannelQuotaItem, BuiltinUsageTemplateMeta};

pub const TEMPLATE_DEEPSEEK: &str = "deepseek";
pub const TEMPLATE_OPENROUTER: &str = "openrouter";
pub const TEMPLATE_MOONSHOT: &str = "moonshot";
pub const TEMPLATE_STEPFUN: &str = "stepfun";
pub const TEMPLATE_NOVITA: &str = "novita";
pub const TEMPLATE_AIHUBMIX: &str = "aihubmix";
pub const TEMPLATE_88API: &str = "88api";
pub const TEMPLATE_ZHIPU_BALANCE: &str = "zhipu_balance";
pub const TEMPLATE_OLLAMA_CLOUD: &str = "ollama_cloud";
pub const TEMPLATE_GLM_CODING: &str = "glm_coding";
pub const TEMPLATE_MINIMAX_PLAN: &str = "minimax_plan";
pub const TEMPLATE_KIMI_CODE: &str = "kimi_code";
pub const TEMPLATE_OPENCODE_GO: &str = "opencode_go";
pub const TEMPLATE_COMMAND_CODE: &str = "command_code";
pub const TEMPLATE_NEWAPI_TOKEN: &str = "newapi_token";
pub const TEMPLATE_NEWAPI_ACCOUNT: &str = "newapi_account";
pub const TEMPLATE_SUB2API: &str = "sub2api";
pub const TEMPLATE_OPENAI_CREDIT_GRANTS: &str = "openai_credit_grants";

pub const MAX_SECONDS_24H: f64 = 86_400.0;
pub const SECONDS_7_DAYS: f64 = 7.0 * 86_400.0;
pub const SECONDS_30_DAYS: f64 = 30.0 * 86_400.0;

#[derive(Clone, Debug)]
pub struct ResolvedUsageTarget<'a> {
    pub base_url: &'a str,
    pub api_key: Option<&'a str>,
    pub access_token: Option<&'a str>,
    pub user_id: Option<&'a str>,
}

impl ResolvedUsageTarget<'_> {
    fn api_key(&self) -> Option<&str> {
        self.api_key.map(str::trim).filter(|value| !value.is_empty())
    }

    fn access_token(&self) -> Option<&str> {
        self.access_token
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    fn user_id(&self) -> Option<&str> {
        self.user_id.map(str::trim).filter(|value| !value.is_empty())
    }
}

#[derive(Clone, Debug, Default)]
pub struct ParsedUsage {
    pub plan: Option<String>,
    pub items: Vec<ChannelQuotaItem>,
}

#[derive(Clone, Debug)]
pub struct BuiltinRequestPlan {
    pub spec: UsageRequestSpec,
    pub account_scope: bool,
}

fn template_meta(
    id: &str,
    category: &str,
    label: &str,
    zh_label: &str,
    description: &str,
    zh_description: &str,
    account_scope: bool,
    requires_access_token: bool,
    requires_user_id: bool,
    default_hosts: &[&str],
) -> BuiltinUsageTemplateMeta {
    BuiltinUsageTemplateMeta {
        id: id.to_string(),
        category: category.to_string(),
        label: label.to_string(),
        zh_label: zh_label.to_string(),
        description: description.to_string(),
        zh_description: zh_description.to_string(),
        account_scope,
        requires_access_token,
        requires_user_id,
        default_hosts: default_hosts.iter().map(|host| host.to_string()).collect(),
    }
}

pub fn list_templates() -> Vec<BuiltinUsageTemplateMeta> {
    vec![
        template_meta(
            TEMPLATE_DEEPSEEK,
            "balance",
            "DeepSeek",
            "DeepSeek",
            "DeepSeek API balance (multi-currency wallets).",
            "DeepSeek API 余额（多币种钱包）。",
            false,
            false,
            false,
            &["api.deepseek.com"],
        ),
        template_meta(
            TEMPLATE_OPENROUTER,
            "balance",
            "OpenRouter",
            "OpenRouter",
            "OpenRouter credits and usage.",
            "OpenRouter 额度与已用金额。",
            false,
            false,
            false,
            &["openrouter.ai"],
        ),
        template_meta(
            TEMPLATE_MOONSHOT,
            "balance",
            "Moonshot (Kimi API)",
            "Moonshot（Kimi API）",
            "Moonshot balance; .cn accounts report CNY and .ai accounts USD.",
            "Moonshot 余额；.cn 站点为人民币，.ai 站点为美元。",
            false,
            false,
            false,
            &["api.moonshot.cn", "api.moonshot.ai"],
        ),
        template_meta(
            TEMPLATE_STEPFUN,
            "balance",
            "StepFun",
            "阶跃星辰 StepFun",
            "StepFun account balance.",
            "阶跃星辰账户余额。",
            false,
            false,
            false,
            &["api.stepfun.com", "api.stepfun.ai"],
        ),
        template_meta(
            TEMPLATE_NOVITA,
            "balance",
            "Novita AI",
            "Novita AI",
            "Novita AI account balance.",
            "Novita AI 账户余额。",
            false,
            false,
            false,
            &["api.novita.ai"],
        ),
        template_meta(
            TEMPLATE_AIHUBMIX,
            "balance",
            "AiHubMix",
            "AiHubMix",
            "AiHubMix key balance, or account balance when an access token is configured.",
            "AiHubMix Key 余额；配置 Access Token 后查询账户余额。",
            false,
            false,
            false,
            &["aihubmix.com"],
        ),
        template_meta(
            TEMPLATE_88API,
            "balance",
            "88API",
            "88API",
            "88API key or account wallet balance (HTTPS 88api.ai / 88api.net only).",
            "88API Key 或账户钱包余额（仅限 HTTPS 的 88api.ai / 88api.net）。",
            false,
            false,
            false,
            &["88api.ai", "88api.net"],
        ),
        template_meta(
            TEMPLATE_ZHIPU_BALANCE,
            "balance",
            "Zhipu / Z.ai Balance",
            "智谱 / Z.ai 余额",
            "Zhipu BigModel or Z.ai account balance.",
            "智谱 BigModel 或 Z.ai 账户余额。",
            false,
            false,
            false,
            &["open.bigmodel.cn", "api.z.ai"],
        ),
        template_meta(
            TEMPLATE_OLLAMA_CLOUD,
            "balance",
            "Ollama Cloud",
            "Ollama Cloud",
            "Ollama Cloud included allowance and purchased credits.",
            "Ollama Cloud 套餐额度与已购余额。",
            false,
            false,
            false,
            &["ollama.com"],
        ),
        template_meta(
            TEMPLATE_GLM_CODING,
            "plan",
            "GLM Coding Plan",
            "GLM Coding Plan 套餐",
            "Zhipu GLM Coding Plan quota windows.",
            "智谱 GLM Coding Plan 套餐配额窗口。",
            false,
            false,
            false,
            &["open.bigmodel.cn", "api.z.ai"],
        ),
        template_meta(
            TEMPLATE_MINIMAX_PLAN,
            "plan",
            "MiniMax Coding Plan",
            "MiniMax 套餐配额",
            "MiniMax Coding Plan interval and weekly windows.",
            "MiniMax Coding Plan 周期与每周配额窗口。",
            false,
            false,
            false,
            &["api.minimaxi.com", "api.minimax.cn", "api.minimax.io"],
        ),
        template_meta(
            TEMPLATE_KIMI_CODE,
            "plan",
            "Kimi Code Plan",
            "Kimi Code 套餐",
            "Kimi Code usage windows from /coding/v1/usages.",
            "Kimi Code /coding/v1/usages 套餐用量窗口。",
            false,
            false,
            false,
            &["api.kimi.com", "api.kimi.ai"],
        ),
        template_meta(
            TEMPLATE_OPENCODE_GO,
            "plan",
            "OpenCode Go",
            "OpenCode Go 套餐",
            "OpenCode Go rolling, weekly and monthly windows.",
            "OpenCode Go 滚动、每周与每月配额窗口。",
            false,
            false,
            false,
            &["opencode.ai"],
        ),
        template_meta(
            TEMPLATE_COMMAND_CODE,
            "plan",
            "Command Code",
            "Command Code 套餐",
            "Command Code 5-hour, weekly and monthly credits.",
            "Command Code 5 小时、每周与每月 credits。",
            false,
            false,
            false,
            &["api.commandcode.ai"],
        ),
        template_meta(
            TEMPLATE_NEWAPI_TOKEN,
            "relay",
            "New API Key Quota",
            "New API Key 额度",
            "New API / One API token usage via /api/usage/token.",
            "New API / One API 令牌额度（/api/usage/token）。",
            false,
            false,
            false,
            &[],
        ),
        template_meta(
            TEMPLATE_NEWAPI_ACCOUNT,
            "relay",
            "New API Account",
            "New API 账户余额",
            "New API account quota via /api/user/self (requires access token and user ID).",
            "New API 账户余额（/api/user/self，需要 Access Token 与 User ID）。",
            true,
            true,
            true,
            &[],
        ),
        template_meta(
            TEMPLATE_SUB2API,
            "relay",
            "Sub2API",
            "Sub2API",
            "Sub2API wallet balance, quota and rate limits via /v1/usage.",
            "Sub2API 钱包、额度与速率窗口（/v1/usage）。",
            false,
            false,
            false,
            &[],
        ),
        template_meta(
            TEMPLATE_OPENAI_CREDIT_GRANTS,
            "relay",
            "OpenAI Credit Grants",
            "OpenAI Credit Grants",
            "OpenAI-compatible /dashboard/billing/credit_grants balance.",
            "OpenAI 兼容的 /dashboard/billing/credit_grants 余额。",
            false,
            false,
            false,
            &[],
        ),
    ]
}

pub fn template_meta_by_id(id: &str) -> Option<BuiltinUsageTemplateMeta> {
    list_templates().into_iter().find(|meta| meta.id == id)
}

fn host_matches_any(host: &str, domains: &[&str]) -> bool {
    domains
        .iter()
        .any(|domain| host_matches_domain(host, domain))
}

/// Match a base URL to the curated official-host templates. Relay templates
/// (empty `default_hosts`) never match by host; they are probed or chosen
/// explicitly.
pub fn template_for_base_url(base_url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(base_url.trim()).ok()?;
    let host = parsed.host_str()?.trim().trim_end_matches('.').to_lowercase();
    if host.is_empty() {
        return None;
    }
    let path = parsed.path().to_lowercase();
    if is_https_url(base_url) && host_matches_any(&host, &["88api.ai", "88api.net"]) {
        return Some(TEMPLATE_88API.to_string());
    }
    if host_matches_any(&host, &["api.kimi.com", "api.kimi.ai"]) && path.contains("/coding") {
        return Some(TEMPLATE_KIMI_CODE.to_string());
    }
    if host_matches_any(&host, &["api.minimaxi.com", "api.minimax.cn", "api.minimax.io"]) {
        return Some(TEMPLATE_MINIMAX_PLAN.to_string());
    }
    if host_matches_any(&host, &["open.bigmodel.cn", "api.z.ai"]) {
        if path.contains("/coding") {
            return Some(TEMPLATE_GLM_CODING.to_string());
        }
        return Some(TEMPLATE_ZHIPU_BALANCE.to_string());
    }
    if host_matches_any(&host, &["api.deepseek.com"]) {
        return Some(TEMPLATE_DEEPSEEK.to_string());
    }
    if host_matches_any(&host, &["openrouter.ai"]) {
        return Some(TEMPLATE_OPENROUTER.to_string());
    }
    if host_matches_any(&host, &["api.moonshot.cn", "api.moonshot.ai"]) {
        return Some(TEMPLATE_MOONSHOT.to_string());
    }
    if host_matches_any(&host, &["api.stepfun.com", "api.stepfun.ai"]) {
        return Some(TEMPLATE_STEPFUN.to_string());
    }
    if host_matches_any(&host, &["api.novita.ai"]) {
        return Some(TEMPLATE_NOVITA.to_string());
    }
    if host_matches_any(&host, &["aihubmix.com"]) {
        return Some(TEMPLATE_AIHUBMIX.to_string());
    }
    if host_matches_any(&host, &["ollama.com"]) {
        return Some(TEMPLATE_OLLAMA_CLOUD.to_string());
    }
    if host_matches_any(&host, &["opencode.ai"]) {
        return Some(TEMPLATE_OPENCODE_GO.to_string());
    }
    if host_matches_any(&host, &["api.commandcode.ai"]) {
        return Some(TEMPLATE_COMMAND_CODE.to_string());
    }
    None
}

fn require_api_key<'a>(target: &'a ResolvedUsageTarget<'_>) -> Result<&'a str, UsageError> {
    target
        .api_key()
        .ok_or_else(|| UsageError::definitive("Missing API key for usage query"))
}

fn parse_base_origin(base_url: &str) -> Result<String, UsageError> {
    let parsed = reqwest::Url::parse(base_url.trim())
        .map_err(|_| UsageError::definitive("Invalid channel base URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(UsageError::definitive(
            "Channel base URL must start with http:// or https://",
        ));
    }
    if parsed.host_str().unwrap_or_default().trim().is_empty() {
        return Err(UsageError::definitive(
            "Channel base URL must include a host",
        ));
    }
    Ok(parsed.origin().ascii_serialization())
}

fn accept_json_headers() -> Vec<(String, String)> {
    vec![("Accept".to_string(), "application/json".to_string())]
}

fn bearer_headers(api_key: &str) -> Vec<(String, String)> {
    let mut headers = accept_json_headers();
    headers.push(("Authorization".to_string(), format!("Bearer {api_key}")));
    headers
}

fn raw_auth_headers(api_key: &str) -> Vec<(String, String)> {
    let mut headers = accept_json_headers();
    headers.push(("Accept-Language".to_string(), "en-US,en".to_string()));
    headers.push(("Authorization".to_string(), api_key.to_string()));
    headers
}

fn kimi_code_base(base_url: &str) -> Result<String, UsageError> {
    let parsed = reqwest::Url::parse(base_url.trim())
        .map_err(|_| UsageError::definitive("Invalid Kimi Code base URL"))?;
    let host = parsed
        .host_str()
        .unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_lowercase();
    if !host_matches_any(&host, &["api.kimi.com", "api.kimi.ai"]) {
        return Err(UsageError::definitive(
            "Kimi Code template requires an api.kimi.com or api.kimi.ai base URL",
        ));
    }
    if !parsed.path().to_lowercase().contains("/coding") {
        return Err(UsageError::definitive(
            "Kimi Code template requires a base URL containing /coding",
        ));
    }
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/coding") {
        Ok(format!("{trimmed}/v1"))
    } else {
        Ok(trimmed.to_string())
    }
}

/// Build the HTTP request for one built-in template.
pub fn build_request(
    template_id: &str,
    target: &ResolvedUsageTarget<'_>,
) -> Result<BuiltinRequestPlan, UsageError> {
    let base_url = target.base_url.trim();
    let host = url_host(base_url).unwrap_or_default();
    let plan = match template_id {
        TEMPLATE_DEEPSEEK => {
            let key = require_api_key(target)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    "https://api.deepseek.com/user/balance",
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_OPENROUTER => {
            let key = require_api_key(target)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    "https://openrouter.ai/api/v1/credits",
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_MOONSHOT => {
            let key = require_api_key(target)?;
            let url = if host_matches_domain(&host, "moonshot.ai") {
                "https://api.moonshot.ai/v1/users/me/balance"
            } else {
                "https://api.moonshot.cn/v1/users/me/balance"
            };
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(url, bearer_headers(key)),
                account_scope: false,
            }
        }
        TEMPLATE_STEPFUN => {
            let key = require_api_key(target)?;
            let url = if host_matches_domain(&host, "stepfun.ai") {
                "https://api.stepfun.ai/v1/accounts"
            } else {
                "https://api.stepfun.com/v1/accounts"
            };
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(url, bearer_headers(key)),
                account_scope: false,
            }
        }
        TEMPLATE_NOVITA => {
            let key = require_api_key(target)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    "https://api.novita.ai/v3/user/balance",
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_AIHUBMIX => {
            if let Some(access_token) = target.access_token() {
                let mut headers = accept_json_headers();
                headers.push(("Authorization".to_string(), access_token.to_string()));
                BuiltinRequestPlan {
                    spec: UsageRequestSpec::get("https://aihubmix.com/api/user/self", headers),
                    account_scope: true,
                }
            } else {
                let key = require_api_key(target)?;
                BuiltinRequestPlan {
                    spec: UsageRequestSpec::get(
                        "https://aihubmix.com/dashboard/billing/remain",
                        bearer_headers(key),
                    ),
                    account_scope: false,
                }
            }
        }
        TEMPLATE_88API => {
            let key = require_api_key(target)?;
            if !is_https_url(base_url) {
                return Err(UsageError::definitive(
                    "88API template only supports HTTPS base URLs on 88api.ai or 88api.net",
                ));
            }
            if !host_matches_any(&host, &["88api.ai", "88api.net"]) {
                return Err(UsageError::definitive(
                    "88API template only supports 88api.ai or 88api.net hosts",
                ));
            }
            let origin = parse_base_origin(base_url)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    format!("{origin}/api/usage/token/"),
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_ZHIPU_BALANCE => {
            let key = require_api_key(target)?;
            let canonical_host = if host_matches_domain(&host, "z.ai") {
                "api.z.ai"
            } else {
                "open.bigmodel.cn"
            };
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    format!("https://{canonical_host}/api/biz/account/query-customer-account-report"),
                    raw_auth_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_OLLAMA_CLOUD => {
            let key = require_api_key(target)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    "https://ollama.com/api/balance",
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_GLM_CODING => {
            let key = require_api_key(target)?;
            let canonical_host = if host_matches_domain(&host, "z.ai") {
                "api.z.ai"
            } else {
                "open.bigmodel.cn"
            };
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    format!("https://{canonical_host}/api/monitor/usage/quota/limit"),
                    raw_auth_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_MINIMAX_PLAN => {
            let key = require_api_key(target)?;
            let canonical_host = if host_matches_domain(&host, "minimax.cn") {
                "api.minimax.cn"
            } else if host_matches_domain(&host, "minimax.io") {
                "api.minimax.io"
            } else {
                "api.minimaxi.com"
            };
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    format!("https://{canonical_host}/v1/token_plan/remains"),
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_KIMI_CODE => {
            let key = require_api_key(target)?;
            let base = kimi_code_base(base_url)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(format!("{base}/usages"), bearer_headers(key)),
                account_scope: false,
            }
        }
        TEMPLATE_OPENCODE_GO => {
            let key = require_api_key(target)?;
            let mut headers = bearer_headers(key);
            let session_id = uuid::Uuid::new_v4().simple().to_string();
            headers.push(("x-opencode-session".to_string(), session_id.clone()));
            headers.push(("x-opencode-session-id".to_string(), session_id));
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    "https://opencode.ai/zen/go/v1/usage",
                    headers,
                ),
                account_scope: false,
            }
        }
        TEMPLATE_COMMAND_CODE => {
            let key = require_api_key(target)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    "https://api.commandcode.ai/alpha/billing/credits",
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_NEWAPI_TOKEN => {
            let key = require_api_key(target)?;
            let origin = parse_base_origin(base_url)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    format!("{origin}/api/usage/token"),
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_NEWAPI_ACCOUNT => {
            let access_token = target.access_token().ok_or_else(|| {
                UsageError::definitive(
                    "New API account template requires an access token and user ID",
                )
            })?;
            let user_id = target.user_id().ok_or_else(|| {
                UsageError::definitive(
                    "New API account template requires an access token and user ID",
                )
            })?;
            let origin = parse_base_origin(base_url)?;
            let mut headers = vec![
                ("Accept".to_string(), "application/json".to_string()),
                (
                    "Authorization".to_string(),
                    format!("Bearer {access_token}"),
                ),
                ("New-Api-User".to_string(), user_id.to_string()),
            ];
            headers.sort_by(|a, b| a.0.cmp(&b.0));
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(format!("{origin}/api/user/self"), headers),
                account_scope: true,
            }
        }
        TEMPLATE_SUB2API => {
            let key = require_api_key(target)?;
            let origin = parse_base_origin(base_url)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    format!("{origin}/v1/usage"),
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        TEMPLATE_OPENAI_CREDIT_GRANTS => {
            let key = require_api_key(target)?;
            let origin = parse_base_origin(base_url)?;
            BuiltinRequestPlan {
                spec: UsageRequestSpec::get(
                    format!("{origin}/dashboard/billing/credit_grants"),
                    bearer_headers(key),
                ),
                account_scope: false,
            }
        }
        _ => return Err(UsageError::definitive("Unknown usage template")),
    };
    Ok(plan)
}

/// Whether a template's snapshot is account-scoped for the given credentials.
pub fn account_scope_for(template_id: &str, access_token: Option<&str>) -> bool {
    match template_id {
        TEMPLATE_NEWAPI_ACCOUNT => true,
        TEMPLATE_AIHUBMIX => access_token
            .map(str::trim)
            .is_some_and(|value| !value.is_empty()),
        _ => false,
    }
}

/// Translate a non-success HTTP reply into a classified error, including the
/// special OpenCode Go 403 hint.
pub fn check_reply_status(template_id: &str, reply: &HttpReply) -> Result<(), UsageError> {
    if (200..=299).contains(&reply.status) {
        return Ok(());
    }
    if template_id == TEMPLATE_OPENCODE_GO && reply.status == 403 {
        return Err(UsageError::definitive(
            "This key has no OpenCode Go subscription: Go belongs to the member who \
             subscribed, in that workspace; use a key created by that member",
        ));
    }
    reply.ensure_success()
}

/// Parse a built-in template's JSON response.
pub fn parse_reply(
    template_id: &str,
    body: &Value,
    target: &ResolvedUsageTarget<'_>,
) -> Result<ParsedUsage, UsageError> {
    match template_id {
        TEMPLATE_DEEPSEEK => parse_deepseek(body),
        TEMPLATE_OPENROUTER => parse_openrouter(body),
        TEMPLATE_MOONSHOT => parse_moonshot(body, target),
        TEMPLATE_STEPFUN => parse_stepfun(body, target),
        TEMPLATE_NOVITA => parse_novita(body),
        TEMPLATE_AIHUBMIX => parse_aihubmix(body, target),
        TEMPLATE_88API => parse_88api(body),
        TEMPLATE_ZHIPU_BALANCE => parse_zhipu_balance(body, target),
        TEMPLATE_OLLAMA_CLOUD => parse_ollama_cloud(body),
        TEMPLATE_GLM_CODING => parse_glm_coding(body),
        TEMPLATE_MINIMAX_PLAN => parse_minimax_plan(body),
        TEMPLATE_KIMI_CODE => parse_kimi_code(body),
        TEMPLATE_OPENCODE_GO => parse_opencode_go(body),
        TEMPLATE_COMMAND_CODE => parse_command_code(body),
        TEMPLATE_NEWAPI_TOKEN => parse_newapi_token(body),
        TEMPLATE_NEWAPI_ACCOUNT => parse_newapi_account(body),
        TEMPLATE_SUB2API => parse_sub2api(body),
        TEMPLATE_OPENAI_CREDIT_GRANTS => parse_openai_credit_grants(body),
        _ => Err(UsageError::definitive("Unknown usage template")),
    }
}

// ---- shared parsing helpers -------------------------------------------------

fn value_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().filter(|v| v.is_finite()),
        Value::String(text) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite()),
        _ => None,
    }
}

fn field_number(value: &Value, field: &str) -> Option<f64> {
    value.get(field).and_then(value_number)
}

fn field_trimmed_str<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn vendor_message(body: &Value) -> Option<String> {
    let raw = body
        .get("message")
        .or_else(|| body.get("msg"))
        .or_else(|| body.get("status_msg"))
        .and_then(|value| match value {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .filter(|text| !text.is_empty())?;
    let truncated: String = raw.chars().take(300).collect();
    Some(truncated)
}

fn envelope_refusal(body: &Value) -> Option<String> {
    let success_false = body.get("success").and_then(Value::as_bool) == Some(false);
    let code_false = body.get("code").and_then(Value::as_bool) == Some(false);
    if success_false || code_false {
        return Some(vendor_message(body).unwrap_or_else(|| "Request rejected".to_string()));
    }
    None
}

fn epoch_to_rfc3339(raw: f64) -> Option<String> {
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let timestamp = if raw >= 1e12 {
        DateTime::<Utc>::from_timestamp_millis(raw.round() as i64)?
    } else {
        DateTime::<Utc>::from_timestamp(raw.round() as i64, 0)?
    };
    Some(timestamp.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn parse_reset_time_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(parsed) = DateTime::parse_from_rfc3339(trimmed) {
                return Some(
                    parsed
                        .with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Secs, true),
                );
            }
            trimmed
                .parse::<f64>()
                .ok()
                .and_then(epoch_to_rfc3339)
        }
        Value::Number(number) => number.as_f64().and_then(epoch_to_rfc3339),
        _ => None,
    }
}

fn parse_reset_field(object: &Value, fields: &[&str]) -> Option<String> {
    for field in fields {
        if let Some(value) = object.get(*field) {
            if let Some(parsed) = parse_reset_time_value(value) {
                return Some(parsed);
            }
        }
    }
    None
}

fn normalize_currency(raw: &str) -> String {
    let trimmed = raw.trim().to_uppercase();
    match trimmed.as_str() {
        "RMB" => "CNY".to_string(),
        "" => "USD".to_string(),
        other => other.to_string(),
    }
}

fn host_is_zai(target: &ResolvedUsageTarget<'_>) -> bool {
    url_host(target.base_url)
        .map(|host| host_matches_domain(&host, "z.ai"))
        .unwrap_or(false)
}

// ---- balance parsers --------------------------------------------------------

fn parse_deepseek(body: &Value) -> Result<ParsedUsage, UsageError> {
    let infos = body
        .get("balance_infos")
        .and_then(Value::as_array)
        .ok_or_else(|| UsageError::definitive("DeepSeek reply is missing balance_infos"))?;
    let mut items = Vec::new();
    for (index, info) in infos.iter().enumerate() {
        let currency = normalize_currency(
            info.get("currency")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        let total_balance = field_number(info, "total_balance").ok_or_else(|| {
            UsageError::definitive(format!(
                "DeepSeek balance_infos[{index}] is missing total_balance"
            ))
        })?;
        let mut item =
            ChannelQuotaItem::balance(Some(currency.clone()), total_balance, &currency, None, None);
        if let Some(granted) = field_number(info, "granted_balance") {
            item.extra = Some(format!("granted: {granted}"));
        }
        if let Some(topped_up) = field_number(info, "topped_up_balance") {
            let extra = match item.extra.take() {
                Some(existing) => format!("{existing}, topped up: {topped_up}"),
                None => format!("topped up: {topped_up}"),
            };
            item.extra = Some(extra);
        }
        items.push(item);
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "DeepSeek reply has no balance entries",
        ));
    }
    if items
        .iter()
        .any(|item| item.remaining.unwrap_or(0.0) > 0.0)
    {
        items.retain(|item| item.remaining.unwrap_or(0.0) > 0.0);
    }
    Ok(ParsedUsage { plan: None, items })
}

fn parse_openrouter(body: &Value) -> Result<ParsedUsage, UsageError> {
    let data = body
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| UsageError::definitive("OpenRouter reply is missing data"))?;
    let total_credits = field_number(data, "total_credits")
        .ok_or_else(|| UsageError::definitive("OpenRouter reply is missing total_credits"))?;
    let total_usage = field_number(data, "total_usage").unwrap_or(0.0);
    let remaining = total_credits - total_usage;
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Credits".to_string()),
            remaining,
            "USD",
            Some(total_usage),
            Some(total_credits),
        )],
    })
}

fn parse_moonshot(
    body: &Value,
    target: &ResolvedUsageTarget<'_>,
) -> Result<ParsedUsage, UsageError> {
    if let Some(code) = body.get("code").and_then(|value| value.as_f64()) {
        if code != 0.0 {
            return Err(UsageError::definitive(
                vendor_message(body).unwrap_or_else(|| format!("Moonshot returned code {code}")),
            ));
        }
    }
    if let Some(refusal) = envelope_refusal(body) {
        return Err(UsageError::definitive(refusal));
    }
    let available = body
        .get("data")
        .and_then(|data| field_number(data, "available_balance"))
        .ok_or_else(|| UsageError::definitive("Moonshot reply has no available_balance"))?;
    let unit = match url_host(target.base_url) {
        Some(host) if host_matches_domain(&host, "moonshot.ai") => "USD",
        _ => "CNY",
    };
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Balance".to_string()),
            available,
            unit,
            None,
            None,
        )],
    })
}

fn parse_stepfun(
    body: &Value,
    target: &ResolvedUsageTarget<'_>,
) -> Result<ParsedUsage, UsageError> {
    if let Some(refusal) = envelope_refusal(body) {
        return Err(UsageError::definitive(refusal));
    }
    let balance = field_number(body, "balance")
        .or_else(|| body.get("data").and_then(|data| field_number(data, "balance")))
        .ok_or_else(|| UsageError::definitive("StepFun reply has no balance"))?;
    let unit = match url_host(target.base_url) {
        Some(host) if host_matches_domain(&host, "stepfun.ai") => "USD",
        _ => "CNY",
    };
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Balance".to_string()),
            balance,
            unit,
            None,
            None,
        )],
    })
}

fn parse_novita(body: &Value) -> Result<ParsedUsage, UsageError> {
    let raw = field_number(body, "availableBalance")
        .or_else(|| body.get("data").and_then(|data| field_number(data, "availableBalance")))
        .ok_or_else(|| UsageError::definitive("Novita reply has no availableBalance"))?;
    let remaining = raw / 10_000.0;
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Balance".to_string()),
            remaining,
            "USD",
            None,
            None,
        )],
    })
}

fn parse_aihubmix(
    body: &Value,
    target: &ResolvedUsageTarget<'_>,
) -> Result<ParsedUsage, UsageError> {
    if target.access_token().is_some() {
        let success = body
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if !success {
            let message = vendor_message(body)
                .unwrap_or_else(|| "AiHubMix did not accept the access token".to_string());
            return Err(UsageError::definitive(format!("API error: {message}")));
        }
        let quota = body
            .get("data")
            .and_then(|data| field_number(data, "quota"))
            .ok_or_else(|| UsageError::definitive("AiHubMix account reply has no quota"))?;
        let remaining = quota / 500_000.0;
        return Ok(ParsedUsage {
            plan: None,
            items: vec![ChannelQuotaItem::balance(
                Some("Account balance".to_string()),
                remaining,
                "USD",
                None,
                None,
            )],
        });
    }
    if let Some(refusal) = envelope_refusal(body) {
        return Err(UsageError::definitive(refusal));
    }
    let remaining = field_number(body, "total_usage").ok_or_else(|| {
        UsageError::definitive("AiHubMix reply has no total_usage balance")
    })?;
    if remaining < 0.0 || remaining == 100_000_000.0 {
        return Err(UsageError::definitive(
            "This key has no limit: add an account access token to see the account balance, \
             or set a limit for the key in the AiHubMix console",
        ));
    }
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Balance".to_string()),
            remaining,
            "USD",
            None,
            None,
        )],
    })
}

fn parse_88api(body: &Value) -> Result<ParsedUsage, UsageError> {
    let code_ok = body.get("code").and_then(Value::as_bool) == Some(true);
    let success_ok = body.get("success").and_then(Value::as_bool) != Some(false);
    let Some(data) = body.get("data").filter(|data| code_ok && success_ok && data.is_object())
    else {
        let message =
            vendor_message(body).unwrap_or_else(|| "Invalid 88API balance response".to_string());
        return Err(UsageError::definitive(message));
    };
    let quota_to_cny = |field: &str| field_number(data, field).map(|value| value / 500_000.0);
    let mut items = Vec::new();
    if let Some(wallet) = data.get("user_quota").filter(|value| value.is_object()) {
        let remaining = wallet
            .get("total_available")
            .and_then(value_number)
            .map(|value| value / 500_000.0)
            .ok_or_else(|| {
                UsageError::definitive("Missing or invalid 88API wallet balance")
            })?;
        let used = wallet
            .get("total_used")
            .and_then(value_number)
            .map(|value| value / 500_000.0);
        items.push(ChannelQuotaItem::balance(
            Some("88API".to_string()),
            remaining,
            "CNY",
            used,
            None,
        ));
    }
    if data.get("unlimited_quota").and_then(Value::as_bool) == Some(false) {
        let remaining = quota_to_cny("total_available").ok_or_else(|| {
            UsageError::definitive("Missing or invalid 88API key balance")
        })?;
        items.push(ChannelQuotaItem::balance(
            Some("88API Key".to_string()),
            remaining,
            "CNY",
            quota_to_cny("total_used"),
            quota_to_cny("total_granted"),
        ));
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "This key has no quota of its own (unlimited): turn on \
             \"Allow querying user quota\" (「允许查询用户额度」) for this key in the 88API \
             console to show the wallet balance",
        ));
    }
    Ok(ParsedUsage { plan: None, items })
}

fn parse_zhipu_balance(
    body: &Value,
    target: &ResolvedUsageTarget<'_>,
) -> Result<ParsedUsage, UsageError> {
    if body.get("success").and_then(Value::as_bool) == Some(false) {
        let message = vendor_message(body).unwrap_or_else(|| "Request rejected".to_string());
        return Err(UsageError::definitive(format!("API error: {message}")));
    }
    let data = body
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| UsageError::definitive("Zhipu balance reply has no data"))?;
    let remaining = field_number(data, "availableBalance")
        .or_else(|| field_number(data, "balance"))
        .ok_or_else(|| {
            UsageError::definitive("Zhipu balance reply has no availableBalance or balance")
        })?;
    let unit = if host_is_zai(target) { "USD" } else { "CNY" };
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Balance".to_string()),
            remaining,
            unit,
            None,
            None,
        )],
    })
}

fn parse_ollama_cloud(body: &Value) -> Result<ParsedUsage, UsageError> {
    let mut items = Vec::new();
    if let Some(included) = body.get("included").filter(|value| value.is_object()) {
        if let (Some(allowance), Some(balance)) = (
            field_number(included, "allowance_usd"),
            field_number(included, "balance_usd"),
        ) {
            if allowance > 0.0 {
                let used = (allowance - balance).clamp(0.0, allowance);
                let percent = used / allowance * 100.0;
                let resets_at = included
                    .get("period")
                    .and_then(|period| parse_reset_field(period, &["until"]));
                let mut item = ChannelQuotaItem::window(
                    Some("Allowance".to_string()),
                    percent,
                    resets_at,
                    Some(used),
                    Some(allowance),
                    Some("USD".to_string()),
                );
                item.remaining = Some(balance);
                items.push(item);
            }
        }
        for (key, label) in [("session", "Session limit"), ("weekly", "Weekly")] {
            if let Some(window) = included.get(key).filter(|value| value.is_object()) {
                if let Some(remaining_percent) = field_number(window, "remaining_percent") {
                    let percent = (100.0 - remaining_percent).clamp(0.0, 100.0);
                    let resets_at = parse_reset_field(window, &["resets_at", "reset_at", "resetsAt"]);
                    items.push(ChannelQuotaItem::window(
                        Some(label.to_string()),
                        percent,
                        resets_at,
                        None,
                        None,
                        None,
                    ));
                }
            }
        }
    }
    if let Some(purchased) = body.get("purchased").filter(|value| value.is_object()) {
        if let Some(balance) = field_number(purchased, "balance_usd") {
            items.push(ChannelQuotaItem::balance(
                Some("Purchased credits".to_string()),
                balance,
                "USD",
                None,
                None,
            ));
        }
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "Ollama Cloud reply has no allowance or balance",
        ));
    }
    Ok(ParsedUsage { plan: None, items })
}

// ---- plan parsers -----------------------------------------------------------

fn parse_glm_coding(body: &Value) -> Result<ParsedUsage, UsageError> {
    if body.get("success").and_then(Value::as_bool) == Some(false) {
        let message = vendor_message(body).unwrap_or_else(|| "No plan in the reply".to_string());
        return Err(UsageError::definitive(message));
    }
    let data = body
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| UsageError::definitive("GLM Coding Plan reply has no data"))?;
    let limits = data
        .get("limits")
        .and_then(Value::as_array)
        .ok_or_else(|| UsageError::definitive("GLM Coding Plan reply has no limits"))?;
    let mut items = Vec::new();
    for limit in limits {
        let limit_type = limit
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let unit = field_number(limit, "unit").unwrap_or(0.0) as i64;
        let number = field_number(limit, "number").unwrap_or(0.0) as i64;
        let percentage = field_number(limit, "percentage").unwrap_or(0.0);
        let resets_at = parse_reset_time_value(limit.get("nextResetTime").unwrap_or(&Value::Null));
        let (label, extra) = if limit_type.eq_ignore_ascii_case("TIME_LIMIT") {
            ("MCP · Month".to_string(), Some("aside".to_string()))
        } else if unit == 3 {
            let hours = if number <= 0 { 5 } else { number.max(1) };
            (format!("{hours} hours"), None)
        } else if unit == 6 {
            ("7 days".to_string(), None)
        } else {
            ("Allowance".to_string(), None)
        };
        let mut item = ChannelQuotaItem::window(
            Some(label),
            percentage,
            resets_at,
            None,
            None,
            None,
        );
        item.extra = extra;
        items.push(item);
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "GLM Coding Plan reply has no quota limits",
        ));
    }
    let plan = field_trimmed_str(data, "level").map(str::to_string);
    Ok(ParsedUsage { plan, items })
}

fn span_label(span_seconds: f64) -> String {
    if !span_seconds.is_finite() || span_seconds <= 0.0 {
        return "Allowance".to_string();
    }
    if (span_seconds - SECONDS_30_DAYS).abs() < 3600.0 {
        return "Month".to_string();
    }
    if span_seconds > MAX_SECONDS_24H && (span_seconds % MAX_SECONDS_24H).abs() < 1.0 {
        return format!("{} days", (span_seconds / MAX_SECONDS_24H).round() as i64);
    }
    if span_seconds >= 3600.0 && (span_seconds % 3600.0).abs() < 1.0 {
        return format!("{} hours", (span_seconds / 3600.0).round() as i64);
    }
    if span_seconds > 0.0 {
        return format!("{} minutes", (span_seconds / 60.0).round() as i64);
    }
    "Allowance".to_string()
}

fn mini_max_count(count: Option<f64>, total: Option<f64>, left: Option<f64>) -> Option<(f64, f64)> {
    let (count, total, left) = (count?, total?, left?);
    if total <= 0.0 || count < 0.0 || count > total {
        return None;
    }
    let as_used = ((total - count) / total * 100.0 - left).abs();
    let as_left = (count / total * 100.0 - left).abs();
    if as_used.min(as_left) > 1.0 {
        return None;
    }
    if as_used < as_left {
        Some((count, total))
    } else {
        Some((total - count, total))
    }
}

fn primitive_status(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().or_else(|| number.as_f64().map(|v| v as i64)).unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn parse_minimax_plan(body: &Value) -> Result<ParsedUsage, UsageError> {
    let base = body
        .get("base_resp")
        .filter(|value| value.is_object())
        .ok_or_else(|| UsageError::definitive("MiniMax reply has no base_resp"))?;
    let status_code = field_number(base, "status_code").unwrap_or(0.0) as i64;
    if status_code != 0 {
        let message = vendor_message(base).unwrap_or_else(|| format!("MiniMax said {status_code}"));
        return Err(UsageError::definitive(message));
    }
    let remains = body
        .get("model_remains")
        .and_then(Value::as_array)
        .ok_or_else(|| UsageError::definitive("MiniMax reply has no model_remains"))?;
    let mut items = Vec::new();
    for bucket in remains {
        let name = bucket
            .get("model_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }
        let interval_total = field_number(bucket, "current_interval_total_count");
        let weekly_total = field_number(bucket, "current_weekly_total_count");
        let interval_status = primitive_status(bucket.get("current_interval_status"));
        let weekly_status = primitive_status(bucket.get("current_weekly_status"));
        if interval_status == 3
            && weekly_status == 3
            && interval_total == Some(0.0)
            && weekly_total == Some(0.0)
        {
            continue;
        }
        let general = name.eq_ignore_ascii_case("general");
        let windows = [
            (
                false,
                field_number(bucket, "current_interval_remaining_percent"),
                interval_status,
                field_number(bucket, "start_time").unwrap_or(0.0),
                field_number(bucket, "end_time").unwrap_or(0.0),
                field_number(bucket, "current_interval_usage_count"),
                interval_total,
            ),
            (
                true,
                field_number(bucket, "current_weekly_remaining_percent"),
                weekly_status,
                field_number(bucket, "weekly_start_time").unwrap_or(0.0),
                field_number(bucket, "weekly_end_time").unwrap_or(0.0),
                field_number(bucket, "current_weekly_usage_count"),
                weekly_total,
            ),
        ];
        for (weekly, left, status, start, end, count, total) in windows {
            if status == 3 || (left.is_none() && status != 2) {
                continue;
            }
            let percent = if status == 2 {
                100.0
            } else {
                (100.0 - left.unwrap_or(0.0)).clamp(0.0, 100.0)
            };
            let span_seconds = if start > 0.0 && end > start {
                end - start
            } else if weekly {
                SECONDS_7_DAYS
            } else {
                0.0
            };
            let mut label = if weekly {
                "7 days".to_string()
            } else {
                span_label(span_seconds)
            };
            if !general {
                let mut chars = name.chars();
                let capitalized = match chars.next() {
                    Some(first) => {
                        format!("{}{}", first.to_uppercase(), chars.as_str())
                    }
                    None => String::new(),
                };
                label = format!("{capitalized} · {label}");
            }
            let resets_at = (end > 0.0).then(|| epoch_to_rfc3339(end)).flatten();
            let (used, total_count) = if status == 2 {
                match mini_max_count(count, total, left) {
                    Some((_, total)) => (Some(total), Some(total)),
                    None => (None, None),
                }
            } else {
                match mini_max_count(count, total, left) {
                    Some((used, total)) => (Some(used), Some(total)),
                    None => (None, None),
                }
            };
            let unit = if used.is_some() && name.eq_ignore_ascii_case("video") {
                Some("videos".to_string())
            } else {
                None
            };
            let mut item = ChannelQuotaItem::window(
                Some(label),
                percent,
                resets_at,
                used,
                total_count,
                unit,
            );
            if !general {
                item.extra = Some("aside".to_string());
            }
            items.push(item);
        }
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "MiniMax reply has no plan windows",
        ));
    }
    Ok(ParsedUsage { plan: None, items })
}

fn kimi_window_from(detail: &Value, name: &str) -> Option<ChannelQuotaItem> {
    let limit = field_number(detail, "limit")?;
    if limit <= 0.0 {
        return None;
    }
    let used = match field_number(detail, "used") {
        Some(used) => used,
        None => {
            let remaining = field_number(detail, "remaining")?;
            limit - remaining
        }
    };
    let percent = (used / limit * 100.0).clamp(0.0, 100.0);
    let resets_at = parse_reset_field(detail, &["resetTime", "resetAt", "reset_at", "reset_time"]);
    Some(ChannelQuotaItem::window(
        Some(name.to_string()),
        percent,
        resets_at,
        None,
        None,
        None,
    ))
}

fn kimi_window_name_from_limits(window: &Value) -> (String, f64) {
    let duration = field_number(window, "duration").unwrap_or(0.0);
    let unit = window
        .get("timeUnit")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_uppercase();
    let span_seconds = if unit.contains("MINUTE") {
        duration * 60.0
    } else if unit.contains("HOUR") {
        duration * 3600.0
    } else if unit.contains("DAY") {
        duration * MAX_SECONDS_24H
    } else if unit.contains("WEEK") {
        duration * SECONDS_7_DAYS
    } else if unit.contains("MONTH") {
        duration * SECONDS_30_DAYS
    } else {
        0.0
    };
    (span_label(span_seconds), span_seconds)
}

fn parse_kimi_code(body: &Value) -> Result<ParsedUsage, UsageError> {
    let mut windows: Vec<(ChannelQuotaItem, f64)> = Vec::new();
    if let Some(limits) = body.get("limits").and_then(Value::as_array) {
        for limit in limits {
            let window = limit.get("window").cloned().unwrap_or(Value::Null);
            let detail = limit
                .get("detail")
                .filter(|value| value.is_object())
                .or_else(|| {
                    limit
                        .get("window")
                        .filter(|value| value.is_object())
                });
            let Some(detail) = detail else {
                continue;
            };
            let (name, span_seconds) = kimi_window_name_from_limits(&window);
            if let Some(item) = kimi_window_from(detail, &name) {
                windows.push((item, span_seconds));
            }
        }
    }
    if let Some(usage) = body.get("usage").filter(|value| value.is_object()) {
        if let Some(item) = kimi_window_from(usage, "7 days") {
            windows.push((item, SECONDS_7_DAYS));
        }
    }
    let mut shares: Vec<(ChannelQuotaItem, f64)> = Vec::new();
    if let Some(usages) = body.get("usages").filter(|value| value.is_object()) {
        let share_specs: [(&str, &str, &str, f64); 4] = [
            ("limit_5h", "limit5h", "5 hours", 5.0 * 3600.0),
            ("limit_7d", "limit7d", "7 days", SECONDS_7_DAYS),
            (
                "limit_month_total",
                "limitMonthTotal",
                "Month",
                SECONDS_30_DAYS,
            ),
            (
                "limit_month_code",
                "limitMonthCode",
                "Month",
                SECONDS_30_DAYS,
            ),
        ];
        for (snake_key, camel_key, name, span_seconds) in share_specs {
            let Some(entry) = usages
                .get(snake_key)
                .or_else(|| usages.get(camel_key))
                .filter(|value| value.is_object())
            else {
                continue;
            };
            if shares
                .iter()
                .any(|(existing, _)| existing.label.as_deref() == Some(name))
            {
                continue;
            }
            let ratio = field_number(entry, "used_ratio")
                .or_else(|| field_number(entry, "usedRatio"));
            let Some(ratio) = ratio else {
                continue;
            };
            let percent = (ratio * 100.0).clamp(0.0, 100.0);
            let resets_at =
                parse_reset_field(entry, &["reset_time", "reset_time", "resetTime", "resetAt", "reset_at"]);
            shares.push((
                ChannelQuotaItem::window(
                    Some(name.to_string()),
                    percent,
                    resets_at,
                    None,
                    None,
                    None,
                ),
                span_seconds,
            ));
        }
    }
    if !shares.is_empty() {
        windows.retain(|(item, _)| {
            !shares
                .iter()
                .any(|(share, _)| share.label == item.label)
        });
        windows.extend(shares);
        windows.sort_by(|a, b| {
            let span_a = if a.1 <= 0.0 { f64::MAX } else { a.1 };
            let span_b = if b.1 <= 0.0 { f64::MAX } else { b.1 };
            span_a.partial_cmp(&span_b).unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    let mut items: Vec<ChannelQuotaItem> = windows.into_iter().map(|(item, _)| item).collect();
    let wallet = body
        .get("booster_wallet")
        .filter(|value| value.is_object())
        .or_else(|| {
            body.get("boosterWallet")
                .filter(|value| value.is_object())
        });
    if let Some(wallet) = wallet {
        if let Some(balance) = wallet.get("balance").filter(|value| value.is_object()) {
            let is_booster = balance.get("type").and_then(Value::as_str) == Some("BOOSTER");
            let amount = field_number(balance, "amount").unwrap_or(0.0);
            if is_booster && amount > 0.0 {
                let amount_left = field_number(balance, "amountLeft").unwrap_or(0.0);
                let left = (amount_left / 1e6).round() / 100.0;
                let mut unit = "USD".to_string();
                for key in ["monthlyChargeLimit", "monthlyUsed"] {
                    if let Some(currency) = wallet
                        .get(key)
                        .and_then(|entry| entry.get("currency"))
                        .and_then(Value::as_str)
                        .filter(|value| !value.trim().is_empty())
                    {
                        unit = currency.trim().to_uppercase();
                        break;
                    }
                }
                items.push(ChannelQuotaItem::balance(
                    Some("Extra usage".to_string()),
                    left,
                    &unit,
                    None,
                    None,
                ));
            }
        }
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "No usage in the Kimi Code reply",
        ));
    }
    Ok(ParsedUsage { plan: None, items })
}

fn parse_opencode_go(body: &Value) -> Result<ParsedUsage, UsageError> {
    let Some(usage) = body.get("usage").filter(|value| value.is_object()) else {
        return Err(UsageError::definitive(
            "Unexpected OpenCode Go usage response: missing usage object",
        ));
    };
    let mut items = Vec::new();
    for (key, label) in [
        ("rolling", "5 hours"),
        ("weekly", "7 days"),
        ("monthly", "Month"),
    ] {
        let Some(window) = usage.get(key).filter(|value| value.is_object()) else {
            continue;
        };
        let Some(percent) = field_number(window, "percent") else {
            continue;
        };
        let resets_at = if percent > 0.0 {
            window
                .get("resetsAt")
                .and_then(|value| parse_reset_time_value(value))
        } else {
            None
        };
        items.push(ChannelQuotaItem::window(
            Some(label.to_string()),
            percent.clamp(0.0, 100.0),
            resets_at,
            None,
            None,
            None,
        ));
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "Unexpected OpenCode Go usage response: no rolling, weekly or monthly window",
        ));
    }
    Ok(ParsedUsage { plan: None, items })
}

struct CommandCodePlanInfo {
    name: Option<String>,
    monthly: f64,
    units: bool,
}

fn command_code_plan(plan_id: &str) -> CommandCodePlanInfo {
    let normalized = plan_id.trim().to_lowercase().replace('_', "-");
    let plans: [(&str, &str, f64, bool); 8] = [
        ("individual-provider", "Provider", 0.0, false),
        ("individual-pro-v1", "Pro", 80.0, true),
        ("individual-goat", "GOAT", 70.0, true),
        ("individual-ultra", "Ultra", 300.0, false),
        ("individual-max", "Max", 150.0, false),
        ("individual-pro", "Pro", 30.0, true),
        ("individual-go", "Go", 10.0, true),
        ("teams-pro", "Teams Pro", 40.0, false),
    ];
    for (prefix, name, monthly, units) in plans {
        if normalized.starts_with(prefix) {
            return CommandCodePlanInfo {
                name: Some(name.to_string()),
                monthly,
                units,
            };
        }
    }
    CommandCodePlanInfo {
        name: None,
        monthly: 0.0,
        units: false,
    }
}

fn parse_command_code_window(window: Option<&Value>, label: &str) -> Option<ChannelQuotaItem> {
    let window = window?.as_object()?;
    let value = Value::Object(window.clone());
    let used = field_number(&value, "used")?;
    let cap = field_number(&value, "cap")?;
    if cap <= 0.0 {
        return None;
    }
    let percent = (used.max(0.0) / cap * 100.0).clamp(0.0, 100.0);
    let resets_at = parse_reset_time_value(window.get("resetAt").unwrap_or(&Value::Null));
    Some(ChannelQuotaItem::window(
        Some(label.to_string()),
        percent,
        resets_at,
        Some(used.max(0.0)),
        Some(cap),
        None,
    ))
}

fn parse_command_code(body: &Value) -> Result<ParsedUsage, UsageError> {
    let credits = body
        .get("credits")
        .filter(|value| value.is_object())
        .ok_or_else(|| UsageError::definitive("Command Code reply is missing credits"))?;
    let plan_id = field_trimmed_str(credits, "planId").unwrap_or_default();
    let plan_info = command_code_plan(plan_id);
    let monthly = field_number(credits, "monthlyCredits");
    let purchased = field_number(credits, "purchasedCredits");
    let free = field_number(credits, "freeCredits");
    if monthly.is_none() && purchased.is_none() && free.is_none() {
        return Err(UsageError::definitive(
            "Command Code reply is missing credit values",
        ));
    }
    let monthly = monthly.unwrap_or(0.0).max(0.0);
    let purchased = purchased.unwrap_or(0.0).max(0.0);
    let free = free.unwrap_or(0.0).max(0.0);
    let total_left = monthly + purchased + free;

    let mut items = Vec::new();
    if let Some(window_limits) = body
        .get("windowLimits")
        .filter(|value| value.is_object())
        .or_else(|| {
            credits
                .get("windowLimits")
                .filter(|value| value.is_object())
        })
    {
        if let Some(item) = parse_command_code_window(window_limits.get("fiveHour"), "5 hours") {
            items.push(item);
        }
        if let Some(item) = parse_command_code_window(window_limits.get("weekly"), "7 days") {
            items.push(item);
        }
    }
    if plan_info.monthly > 0.0 {
        if plan_info.units {
            let pool = plan_info.monthly.max(monthly);
            let used = pool - monthly;
            let percent = if pool > 0.0 {
                (used / pool * 100.0).clamp(0.0, 100.0)
            } else {
                100.0
            };
            let mut display = format!("{} / {} credits", used, pool);
            let extra = total_left - monthly;
            if extra > 0.0 {
                display.push_str(&format!(" + ${extra:.2} extra"));
            }
            let mut item = ChannelQuotaItem::window(
                Some("Credits".to_string()),
                percent,
                None,
                Some(used),
                Some(pool),
                Some("credits".to_string()),
            );
            item.display = Some(display);
            items.push(item);
        } else {
            let pool = plan_info.monthly.max(monthly) + purchased + free;
            let used = pool - total_left;
            let percent = if pool > 0.0 {
                (used / pool * 100.0).clamp(0.0, 100.0)
            } else {
                100.0
            };
            let mut item = ChannelQuotaItem::window(
                Some("Credits".to_string()),
                percent,
                None,
                Some(used),
                Some(pool),
                Some("USD".to_string()),
            );
            item.display = Some(format!("${used:.2} / ${pool:.2}"));
            items.push(item);
        }
    } else {
        items.push(ChannelQuotaItem::balance(
            Some("Credits".to_string()),
            total_left,
            "USD",
            None,
            None,
        ));
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "Command Code reply has no usable quota",
        ));
    }
    let plan = match plan_info.name {
        Some(name) => Some(name),
        None if !plan_id.is_empty() => Some(plan_id.to_string()),
        None => None,
    };
    Ok(ParsedUsage { plan, items })
}

// ---- relay parsers ----------------------------------------------------------

fn newapi_user_hint(message: &str) -> String {
    if message.to_lowercase().contains("new-api-user") {
        format!(
            "Fill in your user ID in the usage query settings beside the access token; the relay said: {message}"
        )
    } else {
        message.to_string()
    }
}

fn parse_newapi_token(body: &Value) -> Result<ParsedUsage, UsageError> {
    if let Some(refusal) = envelope_refusal(body) {
        return Err(UsageError::definitive(newapi_user_hint(&refusal)));
    }
    let data = body
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| UsageError::definitive("New API reply is missing data"))?;
    let unlimited = data
        .get("unlimited_quota")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if unlimited {
        let user_quota = data
            .get("user_quota")
            .filter(|value| value.is_object())
            .ok_or_else(|| {
                UsageError::definitive(
                    "This key has no quota of its own (unlimited): turn on \
                     \"Allow querying user quota\"（「允许查询用户额度」） for this key on the \
                     relay site, or configure the newapi_account template with the account \
                     access token and user ID",
                )
            })?;
        let total_available = field_number(user_quota, "total_available").ok_or_else(|| {
            UsageError::definitive("New API user_quota is missing total_available")
        })?;
        let used = field_number(user_quota, "total_used").map(|value| value / 500_000.0);
        return Ok(ParsedUsage {
            plan: None,
            items: vec![ChannelQuotaItem::balance(
                Some("Account balance".to_string()),
                total_available / 500_000.0,
                "USD",
                used,
                None,
            )],
        });
    }
    let total_available = field_number(data, "total_available").ok_or_else(|| {
        UsageError::definitive("New API reply is missing total_available")
    })?;
    let used = field_number(data, "total_used").map(|value| value / 500_000.0);
    let total = field_number(data, "total_granted").map(|value| value / 500_000.0);
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Key balance".to_string()),
            total_available / 500_000.0,
            "USD",
            used,
            total,
        )],
    })
}

fn parse_newapi_account(body: &Value) -> Result<ParsedUsage, UsageError> {
    if let Some(refusal) = envelope_refusal(body) {
        return Err(UsageError::definitive(newapi_user_hint(&refusal)));
    }
    let data = body
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| UsageError::definitive("New API account reply is missing data"))?;
    let quota = field_number(data, "quota").ok_or_else(|| {
        UsageError::definitive("New API account reply is missing quota")
    })?;
    let remaining = quota / 500_000.0;
    let used = field_number(data, "used_quota").map(|value| value / 500_000.0);
    let total = used.map(|used| remaining + used);
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Account balance".to_string()),
            remaining,
            "USD",
            used,
            total,
        )],
    })
}

fn parse_sub2api(body: &Value) -> Result<ParsedUsage, UsageError> {
    let root = if body.get("remaining").is_none()
        && body.get("balance").is_none()
        && body.get("quota").is_none()
        && body.get("rate_limits").is_none()
    {
        body.get("data")
            .filter(|value| value.is_object())
            .unwrap_or(body)
    } else {
        body
    };
    if let Some(refusal) = envelope_refusal(root) {
        return Err(UsageError::definitive(refusal));
    }
    if root.get("isValid").and_then(Value::as_bool) == Some(false) {
        return Err(UsageError::definitive("Sub2API key is not valid"));
    }
    let quota = root.get("quota").filter(|value| value.is_object());
    let unit = root
        .get("unit")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            quota
                .and_then(|value| value.get("unit"))
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or("USD")
        .trim()
        .to_uppercase();
    let remaining = field_number(root, "remaining")
        .or_else(|| field_number(root, "balance"))
        .or_else(|| quota.and_then(|value| field_number(value, "remaining")));
    let mut items = Vec::new();
    if let Some(remaining) = remaining {
        let used = quota.and_then(|value| field_number(value, "used"));
        let total = quota.and_then(|value| field_number(value, "limit"));
        items.push(ChannelQuotaItem::balance(
            Some("Balance".to_string()),
            remaining,
            &unit,
            used,
            total,
        ));
    }
    if let Some(rate_limits) = root.get("rate_limits").and_then(Value::as_array) {
        for entry in rate_limits {
            let Some(entry) = entry.as_object() else {
                continue;
            };
            let value = Value::Object(entry.clone());
            let window = value
                .get("window")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let label = match window {
                "5h" => "5 hours",
                "1d" => "1 day",
                "7d" => "7 days",
                other => other,
            };
            if label.is_empty() {
                continue;
            }
            let Some(limit) = field_number(&value, "limit") else {
                continue;
            };
            if limit <= 0.0 {
                continue;
            }
            let used = field_number(&value, "used").unwrap_or(0.0).max(0.0);
            let percent = (used / limit * 100.0).clamp(0.0, 100.0);
            let resets_at = value
                .get("reset_at")
                .and_then(parse_reset_time_value);
            items.push(ChannelQuotaItem::window(
                Some(label.to_string()),
                percent,
                resets_at,
                Some(used),
                Some(limit),
                Some(unit.clone()),
            ));
        }
    }
    if items.is_empty() {
        return Err(UsageError::definitive(
            "Sub2API reply has no balance or rate limits",
        ));
    }
    let plan = field_trimmed_str(root, "planName").map(str::to_string);
    Ok(ParsedUsage { plan, items })
}

fn parse_openai_credit_grants(body: &Value) -> Result<ParsedUsage, UsageError> {
    if let Some(refusal) = envelope_refusal(body) {
        return Err(UsageError::definitive(refusal));
    }
    let total_granted = field_number(body, "total_granted");
    let total_used = field_number(body, "total_used");
    let total_available = field_number(body, "total_available").or_else(|| {
        match (total_granted, total_used) {
            (Some(granted), Some(used)) => Some(granted - used),
            _ => None,
        }
    });
    let remaining = total_available.ok_or_else(|| {
        UsageError::definitive("OpenAI credit grants reply has no total_available")
    })?;
    Ok(ParsedUsage {
        plan: None,
        items: vec![ChannelQuotaItem::balance(
            Some("Credits".to_string()),
            remaining,
            "USD",
            total_used,
            total_granted,
        )],
    })
}

/// Extract a masked account hint from a New API base URL; used by tests and
/// callers that want a human-readable origin without path/query secrets.
pub fn origin_for_display(base_url: &str) -> String {
    url_origin(base_url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn target<'a>(base_url: &'a str, key: Option<&'a str>) -> ResolvedUsageTarget<'a> {
        ResolvedUsageTarget {
            base_url,
            api_key: key,
            access_token: None,
            user_id: None,
        }
    }

    #[test]
    fn metadata_lists_all_templates_in_three_categories() {
        let templates = list_templates();
        assert_eq!(templates.len(), 18);
        for id in [
            TEMPLATE_DEEPSEEK,
            TEMPLATE_OPENROUTER,
            TEMPLATE_MOONSHOT,
            TEMPLATE_STEPFUN,
            TEMPLATE_NOVITA,
            TEMPLATE_AIHUBMIX,
            TEMPLATE_88API,
            TEMPLATE_ZHIPU_BALANCE,
            TEMPLATE_OLLAMA_CLOUD,
            TEMPLATE_GLM_CODING,
            TEMPLATE_MINIMAX_PLAN,
            TEMPLATE_KIMI_CODE,
            TEMPLATE_OPENCODE_GO,
            TEMPLATE_COMMAND_CODE,
            TEMPLATE_NEWAPI_TOKEN,
            TEMPLATE_NEWAPI_ACCOUNT,
            TEMPLATE_SUB2API,
            TEMPLATE_OPENAI_CREDIT_GRANTS,
        ] {
            assert!(templates.iter().any(|meta| meta.id == id), "missing {id}");
        }
    }

    #[test]
    fn official_host_detection_requires_host_boundaries_and_https_for_88api() {
        assert_eq!(
            template_for_base_url("https://api.deepseek.com/v1"),
            Some("deepseek".to_string())
        );
        assert_eq!(
            template_for_base_url("https://api.deepseek.com.evil.test/v1"),
            None
        );
        assert_eq!(
            template_for_base_url("https://relay.example.com/api.deepseek.com"),
            None
        );
        assert_eq!(
            template_for_base_url("https://api.88api.ai/v1"),
            Some("88api".to_string())
        );
        assert_eq!(template_for_base_url("http://api.88api.ai/v1"), None);
        assert_eq!(
            template_for_base_url("https://88api.ai.example.com/v1"),
            None
        );
        assert_eq!(
            template_for_base_url("https://api.kimi.com/coding/v1"),
            Some("kimi_code".to_string())
        );
        assert_eq!(template_for_base_url("https://api.kimi.com/v1"), None);
        assert_eq!(
            template_for_base_url("https://open.bigmodel.cn/api/coding/paas/v4"),
            Some("glm_coding".to_string())
        );
        assert_eq!(
            template_for_base_url("https://open.bigmodel.cn/api/paas/v4"),
            Some("zhipu_balance".to_string())
        );
        assert_eq!(
            template_for_base_url("https://api.z.ai/api/coding/paas/v4"),
            Some("glm_coding".to_string())
        );
        assert_eq!(
            template_for_base_url("https://api.minimaxi.com/v1"),
            Some("minimax_plan".to_string())
        );
        assert_eq!(template_for_base_url("https://relay.example.com/v1"), None);
    }

    #[test]
    fn request_builders_cover_custom_and_official_hosts() {
        let plan = build_request(
            TEMPLATE_MINIMAX_PLAN,
            &target("https://api.minimax.io/v1", Some("key")),
        )
        .unwrap();
        assert_eq!(plan.spec.url, "https://api.minimax.io/v1/token_plan/remains");
        assert!(plan
            .spec
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer key"));
        assert!(!plan.account_scope);

        let plan = build_request(
            TEMPLATE_KIMI_CODE,
            &target("https://api.kimi.com/coding", Some("key")),
        )
        .unwrap();
        assert_eq!(plan.spec.url, "https://api.kimi.com/coding/v1/usages");

        let plan = build_request(
            TEMPLATE_NEWAPI_TOKEN,
            &target("https://relay.example.com/v1", Some("key")),
        )
        .unwrap();
        assert_eq!(plan.spec.url, "https://relay.example.com/api/usage/token");

        let account_target = ResolvedUsageTarget {
            base_url: "https://relay.example.com/v1",
            api_key: None,
            access_token: Some("access"),
            user_id: Some("42"),
        };
        let plan = build_request(TEMPLATE_NEWAPI_ACCOUNT, &account_target).unwrap();
        assert!(plan.account_scope);
        assert_eq!(plan.spec.url, "https://relay.example.com/api/user/self");
        assert!(plan
            .spec
            .headers
            .iter()
            .any(|(name, value)| name == "New-Api-User" && value == "42"));
        assert!(plan
            .spec
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer access"));

        let plan = build_request(
            TEMPLATE_AIHUBMIX,
            &ResolvedUsageTarget {
                base_url: "https://aihubmix.com/v1",
                api_key: None,
                access_token: Some("management-token"),
                user_id: None,
            },
        )
        .unwrap();
        assert_eq!(plan.spec.url, "https://aihubmix.com/api/user/self");
        assert!(plan.account_scope);
        assert!(plan
            .spec
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "management-token"));

        let plan = build_request(
            TEMPLATE_ZHIPU_BALANCE,
            &target("https://api.z.ai/api/paas/v4", Some("key")),
        )
        .unwrap();
        assert_eq!(
            plan.spec.url,
            "https://api.z.ai/api/biz/account/query-customer-account-report"
        );
        assert!(plan
            .spec
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "key"));

        let plan = build_request(
            TEMPLATE_GLM_CODING,
            &target("https://open.bigmodel.cn/api/coding/paas/v4", Some("key")),
        )
        .unwrap();
        assert_eq!(
            plan.spec.url,
            "https://open.bigmodel.cn/api/monitor/usage/quota/limit"
        );

        let plan = build_request(
            TEMPLATE_88API,
            &target("https://api.88api.ai/v1", Some("key")),
        )
        .unwrap();
        assert_eq!(plan.spec.url, "https://api.88api.ai/api/usage/token/");

        assert!(build_request(
            TEMPLATE_88API,
            &target("https://api.88api.ai.evil.test/v1", Some("key")),
        )
        .is_err());
        assert!(build_request(
            TEMPLATE_88API,
            &target("http://api.88api.ai/v1", Some("key")),
        )
        .is_err());
        assert!(build_request(
            TEMPLATE_88API,
            &target("https://relay.example.com/88api.ai", Some("key")),
        )
        .is_err());

        let plan = build_request(
            TEMPLATE_OPENCODE_GO,
            &target("https://opencode.ai/zen/go", Some("key")),
        )
        .unwrap();
        assert!(plan
            .spec
            .headers
            .iter()
            .any(|(name, _)| name == "x-opencode-session"));
    }

    #[test]
    fn parses_deepseek_and_filters_zero_wallets_when_any_positive() {
        let body = json!({
            "is_available": true,
            "balance_infos": [
                {"currency": "CNY", "total_balance": "0.00", "granted_balance": "0.00", "topped_up_balance": "0.00"},
                {"currency": "USD", "total_balance": "7.50", "granted_balance": "1.00", "topped_up_balance": "6.50"}
            ]
        });
        let parsed = parse_reply(TEMPLATE_DEEPSEEK, &body, &target("https://api.deepseek.com", None))
            .unwrap();
        assert_eq!(parsed.items.len(), 1);
        assert_eq!(parsed.items[0].remaining, Some(7.5));
        assert_eq!(parsed.items[0].unit.as_deref(), Some("USD"));
        assert_eq!(parsed.items[0].display.as_deref(), Some("$7.50"));

        let zero = json!({
            "balance_infos": [
                {"currency": "CNY", "total_balance": 0},
                {"currency": "USD", "total_balance": 0}
            ]
        });
        let parsed =
            parse_reply(TEMPLATE_DEEPSEEK, &zero, &target("https://api.deepseek.com", None))
                .unwrap();
        assert_eq!(parsed.items.len(), 2);
    }

    #[test]
    fn parses_openrouter_novita_moonshot_stepfun_and_credit_grants() {
        let parsed = parse_openrouter(&json!({
            "data": {"total_credits": "20.5", "total_usage": "3.5"}
        }))
        .unwrap();
        assert_eq!(parsed.items[0].remaining, Some(17.0));
        assert_eq!(parsed.items[0].used, Some(3.5));
        assert_eq!(parsed.items[0].total, Some(20.5));
        assert_eq!(parsed.items[0].unit.as_deref(), Some("USD"));

        let parsed = parse_novita(&json!({"availableBalance": 123_400})).unwrap();
        assert_eq!(parsed.items[0].remaining, Some(12.34));

        let parsed = parse_moonshot(
            &json!({"code": 0, "data": {"available_balance": 49.58}}),
            &target("https://api.moonshot.cn/v1", None),
        )
        .unwrap();
        assert_eq!(parsed.items[0].remaining, Some(49.58));
        assert_eq!(parsed.items[0].unit.as_deref(), Some("CNY"));
        assert_eq!(parsed.items[0].display.as_deref(), Some("¥49.58"));

        let parsed = parse_moonshot(
            &json!({"code": 0, "data": {"available_balance": "12.5"}}),
            &target("https://api.moonshot.ai/v1", None),
        )
        .unwrap();
        assert_eq!(parsed.items[0].unit.as_deref(), Some("USD"));

        let parsed = parse_stepfun(
            &json!({"balance": 26.0}),
            &target("https://api.stepfun.com/v1", None),
        )
        .unwrap();
        assert_eq!(parsed.items[0].remaining, Some(26.0));
        assert_eq!(parsed.items[0].unit.as_deref(), Some("CNY"));

        let parsed = parse_openai_credit_grants(&json!({
            "object": "credit_summary",
            "total_granted": "10.0",
            "total_used": 2.5,
            "total_available": 7.5
        }))
        .unwrap();
        assert_eq!(parsed.items[0].remaining, Some(7.5));
        assert_eq!(parsed.items[0].used, Some(2.5));
        assert_eq!(parsed.items[0].total, Some(10.0));
    }

    #[test]
    fn parses_aihubmix_key_and_account_balance() {
        let key_target = ResolvedUsageTarget {
            base_url: "https://aihubmix.com",
            api_key: Some("key"),
            access_token: None,
            user_id: None,
        };
        let parsed = parse_aihubmix(&json!({"total_usage": 12.5}), &key_target).unwrap();
        assert_eq!(parsed.items[0].remaining, Some(12.5));
        assert!(parse_aihubmix(&json!({"total_usage": -1}), &key_target).is_err());
        assert!(parse_aihubmix(&json!({"total_usage": 100_000_000}), &key_target).is_err());

        let account_target = ResolvedUsageTarget {
            base_url: "https://aihubmix.com",
            api_key: None,
            access_token: Some("token"),
            user_id: None,
        };
        let parsed =
            parse_aihubmix(&json!({"success": true, "data": {"quota": 2_500_000}}), &account_target)
                .unwrap();
        assert_eq!(parsed.items[0].remaining, Some(5.0));
        let error = parse_aihubmix(
            &json!({"success": false, "message": "invalid token"}),
            &account_target,
        )
        .unwrap_err();
        assert!(error.message.contains("invalid token"));
    }

    #[test]
    fn parses_88api_wallet_and_key_quotas() {
        let wallet_only = parse_88api(&json!({
            "code": true,
            "data": {
                "unlimited_quota": true,
                "user_quota": {"total_available": 2_500_000, "total_used": 500_000}
            }
        }))
        .unwrap();
        assert_eq!(wallet_only.items.len(), 1);
        assert_eq!(wallet_only.items[0].remaining, Some(5.0));
        assert_eq!(wallet_only.items[0].unit.as_deref(), Some("CNY"));
        assert_eq!(wallet_only.items[0].display.as_deref(), Some("¥5.00"));

        let both = parse_88api(&json!({
            "code": true,
            "data": {
                "unlimited_quota": false,
                "total_available": 1_000_000,
                "total_used": 500_000,
                "total_granted": 1_500_000,
                "user_quota": {"total_available": 2_500_000}
            }
        }))
        .unwrap();
        assert_eq!(both.items.len(), 2);
        assert_eq!(both.items[1].remaining, Some(2.0));
        assert_eq!(both.items[1].total, Some(3.0));

        let error = parse_88api(&json!({
            "code": true,
            "data": {"unlimited_quota": true}
        }))
        .unwrap_err();
        assert!(error.message.contains("Allow querying user quota"));
        assert!(error.message.contains("允许查询用户额度"));

        let refusal = parse_88api(&json!({"code": false, "message": "无效的令牌"})).unwrap_err();
        assert!(refusal.message.contains("无效的令牌"));
    }

    #[test]
    fn parses_zhipu_balance_with_available_fallback_and_bare_auth() {
        let parsed = parse_zhipu_balance(
            &json!({"code": 200, "success": true, "data": {"availableBalance": 0, "balance": 12.5}}),
            &target("https://open.bigmodel.cn/api/paas/v4", None),
        )
        .unwrap();
        assert_eq!(parsed.items[0].remaining, Some(0.0));

        let parsed = parse_zhipu_balance(
            &json!({"success": true, "data": {"availableBalance": "3.75"}}),
            &target("https://api.z.ai/api/paas/v4", None),
        )
        .unwrap();
        assert_eq!(parsed.items[0].remaining, Some(3.75));
        assert_eq!(parsed.items[0].unit.as_deref(), Some("USD"));

        let error = parse_zhipu_balance(
            &json!({"success": false, "msg": "身份验证失败。"}),
            &target("https://open.bigmodel.cn", None),
        )
        .unwrap_err();
        assert_eq!(error.message, "API error: 身份验证失败。");
    }

    #[test]
    fn parses_ollama_cloud_allowance_legacy_and_purchased() {
        let parsed = parse_ollama_cloud(&json!({
            "included": {
                "balance_usd": 72.5,
                "allowance_usd": 100,
                "period": {"from": "2026-09-15T09:30:00Z", "until": "2026-10-15T09:30:00Z"}
            },
            "purchased": {"balance_usd": 25.0}
        }))
        .unwrap();
        assert_eq!(parsed.items.len(), 2);
        let allowance = parsed
            .items
            .iter()
            .find(|item| item.kind == "window")
            .unwrap();
        assert!((allowance.percent.unwrap() - 27.5).abs() < 1e-9);
        assert_eq!(allowance.used, Some(27.5));
        assert_eq!(
            allowance.resets_at.as_deref(),
            Some("2026-10-15T09:30:00Z")
        );
        let purchased = parsed
            .items
            .iter()
            .find(|item| item.kind == "balance")
            .unwrap();
        assert_eq!(purchased.remaining, Some(25.0));

        let legacy = parse_ollama_cloud(&json!({
            "included": {
                "session": {"remaining_percent": 75, "resets_at": "2026-10-01T07:00:00Z"},
                "weekly": {"remaining_percent": 40, "resets_at": "2026-10-05T00:00:00Z"}
            }
        }))
        .unwrap();
        assert_eq!(legacy.items.len(), 2);
        assert_eq!(legacy.items[0].percent, Some(25.0));
        assert_eq!(legacy.items[1].percent, Some(60.0));
    }

    #[test]
    fn parses_glm_coding_limits() {
        let body = json!({
            "success": true,
            "data": {
                "level": "pro",
                "limits": [
                    {"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 37.5, "nextResetTime": 1767225600000i64},
                    {"type": "TOKENS_LIMIT", "unit": 6, "number": 1, "percentage": 12, "nextResetTime": 1767225600000i64},
                    {"type": "TIME_LIMIT", "unit": 5, "number": 1, "percentage": 4}
                ]
            }
        });
        let parsed = parse_glm_coding(&body).unwrap();
        assert_eq!(parsed.plan.as_deref(), Some("pro"));
        assert_eq!(parsed.items.len(), 3);
        assert_eq!(parsed.items[0].label.as_deref(), Some("5 hours"));
        assert_eq!(parsed.items[0].percent, Some(37.5));
        assert_eq!(
            parsed.items[0].resets_at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(parsed.items[1].label.as_deref(), Some("7 days"));
        assert_eq!(parsed.items[2].label.as_deref(), Some("MCP · Month"));
        assert_eq!(parsed.items[2].extra.as_deref(), Some("aside"));

        let error = parse_glm_coding(&json!({"success": false, "msg": "无可用套餐"})).unwrap_err();
        assert!(error.message.contains("无可用套餐"));
        assert!(parse_glm_coding(&json!({"success": true})).is_err());
    }

    #[test]
    fn parses_minimax_plan_windows_and_status_rules() {
        let body = json!({
            "base_resp": {"status_code": 0, "status_msg": "success"},
            "model_remains": [
                {
                    "model_name": "general",
                    "start_time": 1767225600,
                    "end_time": 1767243600,
                    "current_interval_remaining_percent": 60,
                    "current_interval_status": 1,
                    "weekly_start_time": 1767225600,
                    "weekly_end_time": 1767830400,
                    "current_weekly_remaining_percent": 20,
                    "current_weekly_status": 1
                },
                {
                    "model_name": "video",
                    "start_time": 1767225600,
                    "end_time": 1767225600 + 86400,
                    "current_interval_remaining_percent": 0,
                    "current_interval_status": 2,
                    "current_interval_total_count": 5,
                    "current_interval_usage_count": 5,
                    "weekly_start_time": 1767225600,
                    "weekly_end_time": 1767830400,
                    "current_weekly_remaining_percent": 80,
                    "current_weekly_status": 3
                }
            ]
        });
        let parsed = parse_minimax_plan(&body).unwrap();
        assert_eq!(parsed.items.len(), 3);
        assert_eq!(parsed.items[0].label.as_deref(), Some("5 hours"));
        assert!((parsed.items[0].percent.unwrap() - 40.0).abs() < 1e-9);
        assert_eq!(
            parsed.items[0].resets_at.as_deref(),
            Some("2026-01-01T05:00:00Z")
        );
        assert_eq!(parsed.items[1].label.as_deref(), Some("7 days"));
        assert!((parsed.items[1].percent.unwrap() - 80.0).abs() < 1e-9);
        assert_eq!(parsed.items[2].label.as_deref(), Some("Video · 24 hours"));
        assert_eq!(parsed.items[2].percent, Some(100.0));
        assert_eq!(parsed.items[2].used, Some(5.0));
        assert_eq!(parsed.items[2].total, Some(5.0));
        assert_eq!(parsed.items[2].unit.as_deref(), Some("videos"));

        let error = parse_minimax_plan(&json!({
            "base_resp": {"status_code": 1004, "status_msg": "invalid key"}
        }))
        .unwrap_err();
        assert!(error.message.contains("invalid key"));
        assert!(parse_minimax_plan(&json!({})).is_err());
    }

    #[test]
    fn parses_kimi_code_limits_usage_shares_and_booster() {
        let body = json!({
            "usage": {"limit": "100", "used": "12", "resetTime": "2026-09-30T05:24:18Z"},
            "limits": [
                {"window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"},
                 "detail": {"limit": "100", "remaining": "88", "resetTime": "2026-09-30T05:24:18Z"}}
            ],
            "usages": {
                "limit_5h": {"used_ratio": 0.4372, "reset_time": "2026-09-30T05:24:18Z"},
                "limit_7d": {"usedRatio": 0.5}
            },
            "booster_wallet": {
                "balance": {"type": "BOOSTER", "amount": 5000000, "amountLeft": 250000000},
                "monthlyChargeLimit": {"currency": "CNY"}
            }
        });
        let parsed = parse_kimi_code(&body).unwrap();
        assert_eq!(parsed.items.len(), 3);
        let five_hour = parsed
            .items
            .iter()
            .find(|item| item.label.as_deref() == Some("5 hours"))
            .unwrap();
        assert!((five_hour.percent.unwrap() - 43.72).abs() < 1e-6);
        let week = parsed
            .items
            .iter()
            .find(|item| item.label.as_deref() == Some("7 days"))
            .unwrap();
        assert_eq!(week.percent, Some(50.0));
        let extra = parsed
            .items
            .iter()
            .find(|item| item.label.as_deref() == Some("Extra usage"))
            .unwrap();
        assert_eq!(extra.remaining, Some(2.5));
        assert_eq!(extra.unit.as_deref(), Some("CNY"));

        assert!(parse_kimi_code(&json!({})).is_err());
        assert!(parse_kimi_code(&json!({"usage": {"limit": 10, "used": 1}})).is_ok());

        let only_shares = parse_kimi_code(&json!({
            "usages": {
                "limit_month_total": {"used_ratio": 0.25},
                "limit_month_code": {"used_ratio": 0.9}
            }
        }))
        .unwrap();
        assert_eq!(only_shares.items.len(), 1);
        assert_eq!(only_shares.items[0].label.as_deref(), Some("Month"));
        assert_eq!(only_shares.items[0].percent, Some(25.0));
    }

    #[test]
    fn parses_opencode_go_and_zero_percent_placeholder() {
        let parsed = parse_opencode_go(&json!({
            "usage": {
                "rolling": {"status": "ok", "percent": 37, "resetsAt": "2026-08-26T14:12:03Z"},
                "weekly": {"status": "ok", "percent": 0, "resetsAt": "2026-08-30T14:12:03Z"},
                "monthly": {"status": "rate-limited", "percent": 100, "resetsAt": "2026-08-31T14:12:03Z"}
            }
        }))
        .unwrap();
        assert_eq!(parsed.items.len(), 3);
        assert_eq!(parsed.items[0].label.as_deref(), Some("5 hours"));
        assert_eq!(parsed.items[0].percent, Some(37.0));
        assert_eq!(
            parsed.items[0].resets_at.as_deref(),
            Some("2026-08-26T14:12:03Z")
        );
        assert_eq!(parsed.items[1].percent, Some(0.0));
        assert!(parsed.items[1].resets_at.is_none());
        assert_eq!(parsed.items[2].percent, Some(100.0));

        assert!(parse_opencode_go(&json!({"usage": {}})).is_err());
        let error = parse_opencode_go(&json!({"data": {}})).unwrap_err();
        assert!(error.message.to_lowercase().contains("unexpected"));

        let reply = HttpReply {
            status: 403,
            body: String::new(),
            origin: "https://opencode.ai".to_string(),
        };
        let error = check_reply_status(TEMPLATE_OPENCODE_GO, &reply).unwrap_err();
        assert!(error.message.to_lowercase().contains("no opencode go subscription"));
    }

    #[test]
    fn parses_command_code_windows_and_plan_names() {
        let body = json!({
            "credits": {
                "planId": "individual-goat-monthly",
                "monthlyCredits": 41.2,
                "purchasedCredits": 5,
                "freeCredits": 0
            },
            "windowLimits": {
                "limited": true,
                "fiveHour": {"used": 3.1, "cap": 10, "resetAt": 1790000000000i64},
                "weekly": {"used": 12, "cap": 40, "resetAt": "2026-09-25T00:00:00Z"}
            }
        });
        let parsed = parse_command_code(&body).unwrap();
        assert_eq!(parsed.plan.as_deref(), Some("GOAT"));
        assert_eq!(parsed.items.len(), 3);
        assert_eq!(parsed.items[0].label.as_deref(), Some("5 hours"));
        assert!((parsed.items[0].percent.unwrap() - 31.0).abs() < 1e-9);
        assert_eq!(parsed.items[0].resets_at.is_some(), true);
        assert_eq!(parsed.items[1].label.as_deref(), Some("7 days"));
        assert_eq!(parsed.items[1].percent, Some(30.0));
        assert_eq!(
            parsed.items[1].resets_at.as_deref(),
            Some("2026-09-25T00:00:00Z")
        );
        assert_eq!(parsed.items[2].label.as_deref(), Some("Credits"));
        assert_eq!(parsed.items[2].kind, "window");
        assert_eq!(parsed.items[2].unit.as_deref(), Some("credits"));

        assert!(parse_command_code(&json!({"windowLimits": {}})).is_err());
        assert_eq!(
            command_code_plan("individual-pro-v1").name.as_deref(),
            Some("Pro")
        );
        assert_eq!(
            command_code_plan("individual-provider").name.as_deref(),
            Some("Provider")
        );
        assert_eq!(
            command_code_plan("teams-pro-2026").name.as_deref(),
            Some("Teams Pro")
        );
    }

    #[test]
    fn parses_newapi_token_unlimited_user_quota_and_hint() {
        let limited = parse_newapi_token(&json!({
            "code": true,
            "data": {
                "unlimited_quota": false,
                "total_available": 1_000_000,
                "total_used": 500_000,
                "total_granted": 1_500_000
            }
        }))
        .unwrap();
        assert_eq!(limited.items[0].remaining, Some(2.0));
        assert_eq!(limited.items[0].used, Some(1.0));
        assert_eq!(limited.items[0].total, Some(3.0));
        assert_eq!(limited.items[0].unit.as_deref(), Some("USD"));

        let unlimited_with_wallet = parse_newapi_token(&json!({
            "success": true,
            "data": {
                "unlimited_quota": true,
                "user_quota": {"total_available": 2_500_000, "total_used": 500_000}
            }
        }))
        .unwrap();
        assert_eq!(unlimited_with_wallet.items[0].remaining, Some(5.0));
        assert_eq!(unlimited_with_wallet.items[0].used, Some(1.0));

        let error = parse_newapi_token(&json!({
            "code": true,
            "data": {"unlimited_quota": true}
        }))
        .unwrap_err();
        assert!(error.message.contains("Allow querying user quota"));
        assert!(error.message.contains("允许查询用户额度"));

        let refusal = parse_newapi_token(&json!({"success": false, "message": "无效的令牌"}))
            .unwrap_err();
        assert!(refusal.message.contains("无效的令牌"));
    }

    #[test]
    fn parses_newapi_account_and_user_hint() {
        let parsed = parse_newapi_account(&json!({
            "success": true,
            "data": {"quota": 2_500_000, "used_quota": 500_000}
        }))
        .unwrap();
        assert_eq!(parsed.items[0].remaining, Some(5.0));
        assert_eq!(parsed.items[0].used, Some(1.0));
        assert_eq!(parsed.items[0].total, Some(6.0));

        let refusal = parse_newapi_account(&json!({
            "success": false,
            "message": "Unauthorized, New-Api-User header not provided"
        }))
        .unwrap_err();
        assert!(refusal.message.contains("user ID"));
    }

    #[test]
    fn parses_sub2api_wallet_quota_and_rate_limits() {
        let wallet = parse_sub2api(&json!({
            "mode": "unrestricted",
            "isValid": true,
            "planName": "钱包余额",
            "remaining": 7.25,
            "unit": "USD",
            "balance": 7.25
        }))
        .unwrap();
        assert_eq!(wallet.plan.as_deref(), Some("钱包余额"));
        assert_eq!(wallet.items.len(), 1);
        assert_eq!(wallet.items[0].remaining, Some(7.25));
        assert_eq!(wallet.items[0].unit.as_deref(), Some("USD"));

        let limited = parse_sub2api(&json!({
            "mode": "quota_limited",
            "isValid": true,
            "status": "active",
            "quota": {"limit": 20, "used": 11.61, "remaining": 8.39, "unit": "USD"},
            "remaining": "8.39",
            "unit": "USD",
            "rate_limits": [
                {"window": "5h", "limit": 10, "used": 2, "reset_at": "2026-09-25T00:00:00Z"},
                {"window": "7d", "limit": 40, "used": 12.5, "reset_at": "2026-09-30T00:00:00Z"}
            ]
        }))
        .unwrap();
        assert_eq!(limited.items.len(), 3);
        assert_eq!(limited.items[0].remaining, Some(8.39));
        assert_eq!(limited.items[0].used, Some(11.61));
        assert_eq!(limited.items[0].total, Some(20.0));
        assert_eq!(limited.items[1].label.as_deref(), Some("5 hours"));
        assert_eq!(limited.items[1].percent, Some(20.0));
        assert_eq!(
            limited.items[1].resets_at.as_deref(),
            Some("2026-09-25T00:00:00Z")
        );
        assert_eq!(limited.items[2].label.as_deref(), Some("7 days"));
        assert!((limited.items[2].percent.unwrap() - 31.25).abs() < 1e-9);

        let invalid = parse_sub2api(&json!({"isValid": false})).unwrap_err();
        assert!(invalid.message.to_lowercase().contains("not valid"));

        let windows_only = parse_sub2api(&json!({
            "isValid": true,
            "rate_limits": [{"window": "1d", "limit": 5, "used": 1}]
        }))
        .unwrap();
        assert_eq!(windows_only.items[0].label.as_deref(), Some("1 day"));
        assert_eq!(windows_only.items[0].percent, Some(20.0));
    }
}
