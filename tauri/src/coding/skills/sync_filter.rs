//! Shared Skills sync filtering for SSH and WSL remote sync.
//!
//! The filter selects which managed Skills should be synced to a remote
//! environment. Unselected Skills are treated as absent from the local set,
//! so their previously synced remote targets are cleaned up by the existing
//! orphan cleanup (owned targets only).

use std::collections::HashSet;

use super::types::Skill;

pub const SKILLS_SYNC_MODE_ALL: &str = "all";
pub const SKILLS_SYNC_MODE_INCLUDE: &str = "include";
pub const SKILLS_SYNC_MODE_EXCLUDE: &str = "exclude";

pub fn default_skills_sync_mode() -> String {
    SKILLS_SYNC_MODE_ALL.to_string()
}

/// Validate a user-provided sync mode. Leading/trailing whitespace is ignored;
/// anything other than `all` / `include` / `exclude` returns an error.
pub fn validate_skills_sync_mode(mode: &str) -> Result<String, String> {
    let trimmed = mode.trim();
    match trimmed {
        SKILLS_SYNC_MODE_ALL | SKILLS_SYNC_MODE_INCLUDE | SKILLS_SYNC_MODE_EXCLUDE => {
            Ok(trimmed.to_string())
        }
        other => Err(format!(
            "无效的 Skills 同步筛选模式 '{}'，仅支持 all / include / exclude",
            other
        )),
    }
}

/// Normalize a persisted mode value, falling back to `all` when missing or invalid.
pub fn normalize_skills_sync_mode(mode: Option<&str>) -> String {
    mode.and_then(|value| validate_skills_sync_mode(value).ok())
        .unwrap_or_else(default_skills_sync_mode)
}

/// Trim entries, drop empty strings, and deduplicate while preserving order.
///
/// Skill IDs are kept verbatim (for example `builtin:ai-toolbox`); never run
/// them through `db_clean_id`.
pub fn normalize_skills_sync_ids(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for id in ids {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            normalized.push(trimmed.to_string());
        }
    }
    normalized
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillsSyncFilter {
    pub enabled: bool,
    pub mode: String,
    pub skill_ids: Vec<String>,
}

/// Select the Skills that should be synced to a remote environment.
///
/// - Filter disabled or mode `all`: every Skill is selected.
/// - `include`: only Skills whose ID is listed (empty list selects none).
/// - `exclude`: only Skills whose ID is not listed.
pub fn filter_skills_for_remote_sync<'a>(
    skills: &'a [Skill],
    filter: &SkillsSyncFilter,
) -> Vec<&'a Skill> {
    if !filter.enabled {
        return skills.iter().collect();
    }

    let mode = normalize_skills_sync_mode(Some(&filter.mode));
    match mode.as_str() {
        SKILLS_SYNC_MODE_INCLUDE => {
            let selected_ids: HashSet<&str> =
                filter.skill_ids.iter().map(String::as_str).collect();
            skills
                .iter()
                .filter(|skill| selected_ids.contains(skill.id.as_str()))
                .collect()
        }
        SKILLS_SYNC_MODE_EXCLUDE => {
            let excluded_ids: HashSet<&str> =
                filter.skill_ids.iter().map(String::as_str).collect();
            skills
                .iter()
                .filter(|skill| !excluded_ids.contains(skill.id.as_str()))
                .collect()
        }
        _ => skills.iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_skill(id: &str, name: &str) -> Skill {
        Skill {
            id: id.to_string(),
            name: name.to_string(),
            source_type: "local".to_string(),
            source_ref: None,
            source_revision: None,
            central_path: format!("skills/{name}"),
            content_hash: None,
            created_at: 0,
            updated_at: 0,
            last_sync_at: None,
            status: "ok".to_string(),
            sort_index: 0,
            user_group: None,
            group_id: None,
            user_note: None,
            management_enabled: true,
            disabled_previous_tools: vec![],
            tags: vec![],
            enabled_tools: vec![],
            sync_details: None,
        }
    }

    fn sample_skills() -> Vec<Skill> {
        vec![
            build_skill("builtin:ai-toolbox", "ai-toolbox"),
            build_skill("skill-a", "alpha"),
            build_skill("skill-b", "beta"),
        ]
    }

    fn ids_of(selected: &[&Skill]) -> Vec<String> {
        selected.iter().map(|skill| skill.id.clone()).collect()
    }

    #[test]
    fn default_mode_is_all() {
        assert_eq!(default_skills_sync_mode(), "all");
    }

    #[test]
    fn validate_mode_accepts_trimmed_known_values() {
        assert_eq!(validate_skills_sync_mode("all").unwrap(), "all");
        assert_eq!(validate_skills_sync_mode(" include ").unwrap(), "include");
        assert_eq!(validate_skills_sync_mode("\texclude\n").unwrap(), "exclude");
    }

    #[test]
    fn validate_mode_rejects_unknown_values() {
        for invalid in ["", " ", "ALL", "only", "foo"] {
            assert!(
                validate_skills_sync_mode(invalid).is_err(),
                "mode {invalid:?} should be rejected"
            );
        }
    }

    #[test]
    fn normalize_mode_falls_back_to_all_for_missing_or_invalid() {
        assert_eq!(normalize_skills_sync_mode(Some(" exclude ")), "exclude");
        assert_eq!(normalize_skills_sync_mode(Some("nonsense")), "all");
        assert_eq!(normalize_skills_sync_mode(None), "all");
        assert_eq!(normalize_skills_sync_mode(Some("  ")), "all");
    }

    #[test]
    fn normalize_ids_trims_drops_empty_and_dedups_preserving_order() {
        let input = vec![
            " skill-b ".to_string(),
            "".to_string(),
            "builtin:ai-toolbox".to_string(),
            "skill-b".to_string(),
            "   ".to_string(),
            "skill-a".to_string(),
        ];

        assert_eq!(
            normalize_skills_sync_ids(&input),
            vec![
                "skill-b".to_string(),
                "builtin:ai-toolbox".to_string(),
                "skill-a".to_string(),
            ]
        );
    }

    #[test]
    fn filter_disabled_ignores_include_and_exclude() {
        let skills = sample_skills();
        for mode in [SKILLS_SYNC_MODE_INCLUDE, SKILLS_SYNC_MODE_EXCLUDE] {
            let filter = SkillsSyncFilter {
                enabled: false,
                mode: mode.to_string(),
                skill_ids: vec!["skill-a".to_string()],
            };
            let selected = filter_skills_for_remote_sync(&skills, &filter);
            assert_eq!(selected.len(), skills.len(), "mode={mode}");
        }
    }

    #[test]
    fn filter_all_mode_returns_every_skill() {
        let skills = sample_skills();
        let filter = SkillsSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_ALL.to_string(),
            skill_ids: vec!["skill-a".to_string()],
        };

        let selected = filter_skills_for_remote_sync(&skills, &filter);
        assert_eq!(ids_of(&selected), vec!["builtin:ai-toolbox", "skill-a", "skill-b"]);
    }

    #[test]
    fn filter_invalid_mode_falls_back_to_all() {
        let skills = sample_skills();
        let filter = SkillsSyncFilter {
            enabled: true,
            mode: "unknown".to_string(),
            skill_ids: vec!["skill-a".to_string()],
        };

        let selected = filter_skills_for_remote_sync(&skills, &filter);
        assert_eq!(selected.len(), skills.len());
    }

    #[test]
    fn filter_include_selects_only_listed_ids_including_builtin() {
        let skills = sample_skills();
        let filter = SkillsSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_INCLUDE.to_string(),
            skill_ids: vec!["builtin:ai-toolbox".to_string(), "skill-a".to_string()],
        };

        let selected = filter_skills_for_remote_sync(&skills, &filter);
        assert_eq!(ids_of(&selected), vec!["builtin:ai-toolbox", "skill-a"]);
    }

    #[test]
    fn filter_include_with_empty_ids_selects_nothing() {
        let skills = sample_skills();
        let filter = SkillsSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_INCLUDE.to_string(),
            skill_ids: vec![],
        };

        assert!(filter_skills_for_remote_sync(&skills, &filter).is_empty());
    }

    #[test]
    fn filter_exclude_drops_listed_ids() {
        let skills = sample_skills();
        let filter = SkillsSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_EXCLUDE.to_string(),
            skill_ids: vec!["skill-a".to_string(), "builtin:ai-toolbox".to_string()],
        };

        let selected = filter_skills_for_remote_sync(&skills, &filter);
        assert_eq!(ids_of(&selected), vec!["skill-b"]);
    }
}
