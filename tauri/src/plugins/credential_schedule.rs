//! Unified credential/account scheduling strategies.
//!
//! Plugin accounts and custom-channel API keys share one vocabulary of
//! scheduling modes. Each scope (a provider id or channel id) owns an
//! in-memory cursor, a rate-limit cooldown table and sticky-session bindings.
//! Nothing here is persisted; a restart starts the rotation over.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Default strategy: identical to the previous always-rotate behaviour.
pub const DEFAULT_SCHEDULE_STRATEGY: &str = "round_robin";

pub const SCHEDULE_STRATEGIES: [&str; 6] = [
    "sticky",
    "random",
    "round_robin",
    "round_robin_on_success",
    "priority",
    "fixed",
];

/// How long a sticky session stays bound to its candidate.
pub const STICKY_TTL: Duration = Duration::from_secs(30 * 60);

/// Upper bound on live sticky bindings; the entry expiring soonest is dropped
/// first, so an authority reset can never grow this map without bound.
const STICKY_CAPACITY: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChannelScheduleStrategy {
    /// Pin the previously selected candidate to the same `session_key` (TTL
    /// 30 minutes); bind a random available candidate on a miss.
    Sticky,
    /// Pick a random available candidate on every request.
    Random,
    /// Advance the cursor on every selection (previous `AutoRotate`).
    #[default]
    RoundRobin,
    /// Select at the cursor without advancing; advance only after a success.
    RoundRobinOnSuccess,
    /// Always pick the first available candidate in order.
    Priority,
    /// Stay on the current cursor candidate until it becomes unavailable.
    Fixed,
}

impl ChannelScheduleStrategy {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "sticky" => Ok(Self::Sticky),
            "random" => Ok(Self::Random),
            "round_robin" => Ok(Self::RoundRobin),
            "round_robin_on_success" => Ok(Self::RoundRobinOnSuccess),
            "priority" => Ok(Self::Priority),
            "fixed" => Ok(Self::Fixed),
            other => Err(format!(
                "Invalid credential scheduling strategy '{other}'; expected {}",
                SCHEDULE_STRATEGIES.join(", ")
            )),
        }
    }

    /// Router-side parse: stored values that no longer parse fall back to the
    /// default instead of failing a gateway request.
    pub fn from_name_or_default(value: &str) -> Self {
        Self::parse(value).unwrap_or_default()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sticky => "sticky",
            Self::Random => "random",
            Self::RoundRobin => "round_robin",
            Self::RoundRobinOnSuccess => "round_robin_on_success",
            Self::Priority => "priority",
            Self::Fixed => "fixed",
        }
    }
}

/// Validate a user-supplied strategy and return its canonical spelling.
pub fn normalize_schedule_strategy(value: &str) -> Result<String, String> {
    ChannelScheduleStrategy::parse(value).map(|strategy| strategy.as_str().to_string())
}

/// Canonical spelling of a stored strategy, falling back to the default.
pub fn schedule_strategy_or_default(value: &str) -> &'static str {
    ChannelScheduleStrategy::from_name_or_default(value).as_str()
}

#[derive(Clone, Debug)]
struct StickyBinding {
    candidate: String,
    expires_at: Instant,
}

#[derive(Clone, Debug)]
struct PendingSuccess {
    candidate: String,
    index: usize,
}

/// In-memory selection state shared by a set of credential slots.
#[derive(Default)]
pub struct CredentialSlotRouter {
    cursors: Mutex<HashMap<String, usize>>,
    cooldowns: Mutex<HashMap<String, Instant>>,
    sticky: Mutex<HashMap<(String, String), StickyBinding>>,
    pending_success: Mutex<HashMap<String, PendingSuccess>>,
}

impl CredentialSlotRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pick the slot for one attempt.
    ///
    /// `candidates` are the available slots in display order. An empty list
    /// returns `None`; every candidate cooling down falls back to the one whose
    /// cooldown expires soonest so the request is still attempted.
    pub fn select(
        &self,
        scope: &str,
        strategy: ChannelScheduleStrategy,
        session_key: Option<&str>,
        candidates: &[String],
    ) -> Option<String> {
        if candidates.is_empty() {
            return None;
        }
        let now = Instant::now();
        let cooling = self.cooling_snapshot(scope, now);
        let is_available = |index: usize| !cooling.contains_key(&candidates[index]);
        let session_key = session_key.map(str::trim).filter(|key| !key.is_empty());

        if strategy == ChannelScheduleStrategy::Sticky {
            if let Some(session_key) = session_key {
                let binding = self.sticky.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(bound) = binding.get(&(scope.to_string(), session_key.to_string())) {
                    if bound.expires_at > now {
                        if let Some(index) =
                            candidates.iter().position(|candidate| candidate == &bound.candidate)
                        {
                            if is_available(index) {
                                let candidate = bound.candidate.clone();
                                drop(binding);
                                self.bind_sticky(scope, session_key, &candidate, now);
                                return Some(candidate);
                            }
                        }
                    }
                }
            }
        }

        let selected = match strategy {
            ChannelScheduleStrategy::Priority => (0..candidates.len()).find(|index| is_available(*index)),
            ChannelScheduleStrategy::RoundRobin | ChannelScheduleStrategy::RoundRobinOnSuccess => {
                let start = self.cursor(scope) % candidates.len();
                let found = (0..candidates.len())
                    .map(|offset| (start + offset) % candidates.len())
                    .find(|index| is_available(*index));
                if let Some(index) = found {
                    if strategy == ChannelScheduleStrategy::RoundRobin {
                        self.cursors
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(scope.to_string(), index + 1);
                    } else {
                        self.pending_success
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(
                                scope.to_string(),
                                PendingSuccess {
                                    candidate: candidates[index].clone(),
                                    index,
                                },
                            );
                    }
                }
                found
            }
            ChannelScheduleStrategy::Fixed => {
                let start = self.cursor(scope) % candidates.len();
                if is_available(start) {
                    Some(start)
                } else {
                    let found = (1..candidates.len())
                        .map(|offset| (start + offset) % candidates.len())
                        .find(|index| is_available(*index));
                    if let Some(index) = found {
                        self.cursors
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(scope.to_string(), index);
                    }
                    found
                }
            }
            ChannelScheduleStrategy::Random | ChannelScheduleStrategy::Sticky => {
                let available = (0..candidates.len())
                    .filter(|index| is_available(*index))
                    .collect::<Vec<_>>();
                if available.is_empty() {
                    None
                } else {
                    let pick = (uuid::Uuid::new_v4().as_u128() as usize) % available.len();
                    Some(available[pick])
                }
            }
        };

        let selected = match selected {
            Some(index) => Some(candidates[index].clone()),
            None => cooling
                .iter()
                .filter(|(candidate, _)| candidates.iter().any(|slot| slot == *candidate))
                .min_by_key(|(_, until)| **until)
                .map(|(candidate, _)| candidate.clone())
                .or_else(|| candidates.first().cloned()),
        };
        if strategy == ChannelScheduleStrategy::Sticky {
            if let (Some(session_key), Some(candidate)) = (session_key, selected.as_deref()) {
                if candidates.iter().any(|slot| slot == candidate) && is_available(
                    candidates
                        .iter()
                        .position(|slot| slot == candidate)
                        .unwrap_or(0),
                ) {
                    self.bind_sticky(scope, session_key, candidate, now);
                }
            }
        }
        selected
    }

    /// Record one successful request for `candidate`.
    ///
    /// `round_robin_on_success` advances its cursor here; `sticky` renews (or
    /// creates) the session binding.
    pub fn record_success(
        &self,
        scope: &str,
        strategy: ChannelScheduleStrategy,
        session_key: Option<&str>,
        candidate: &str,
    ) {
        let now = Instant::now();
        match strategy {
            ChannelScheduleStrategy::Sticky => {
                if let Some(session_key) = session_key.map(str::trim).filter(|key| !key.is_empty()) {
                    self.bind_sticky(scope, session_key, candidate, now);
                }
            }
            ChannelScheduleStrategy::RoundRobinOnSuccess => {
                let pending = self
                    .pending_success
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(scope);
                if let Some(pending) = pending {
                    if pending.candidate == candidate {
                        self.cursors
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .insert(scope.to_string(), pending.index + 1);
                    }
                }
            }
            _ => {}
        }
    }

    /// Drop the sticky binding of `(scope, session_key)`.
    ///
    /// Returns `true` when a binding existed and was removed. Empty or
    /// whitespace-only arguments are ignored and return `false`.
    pub fn clear_sticky(&self, scope: &str, session_key: &str) -> bool {
        let session_key = session_key.trim();
        if scope.trim().is_empty() || session_key.is_empty() {
            return false;
        }
        self.sticky
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&(scope.to_string(), session_key.to_string()))
            .is_some()
    }

    /// Skip `candidate` for `duration`.
    pub fn mark_cooldown(&self, scope: &str, candidate: &str, duration: Duration) {
        self.cooldowns
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(cooldown_key(scope, candidate), Instant::now() + duration);
    }

    pub fn is_cooling(&self, scope: &str, candidate: &str) -> bool {
        let now = Instant::now();
        let mut cooldowns = self.cooldowns.lock().unwrap_or_else(|p| p.into_inner());
        match cooldowns.get(&cooldown_key(scope, candidate)).copied() {
            Some(until) if until > now => true,
            Some(_) => {
                cooldowns.remove(&cooldown_key(scope, candidate));
                false
            }
            None => false,
        }
    }

    /// The candidates of `scope` that are currently cooling down.
    pub fn cooling_down(&self, scope: &str) -> Vec<String> {
        self.cooling_snapshot(scope, Instant::now())
            .into_keys()
            .collect()
    }

    fn cursor(&self, scope: &str) -> usize {
        self.cursors
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(scope)
            .copied()
            .unwrap_or(0)
    }

    fn cooling_snapshot(&self, scope: &str, now: Instant) -> HashMap<String, Instant> {
        let prefix = format!("{scope}\u{1}");
        let mut cooldowns = self.cooldowns.lock().unwrap_or_else(|p| p.into_inner());
        cooldowns.retain(|_, until| *until > now);
        cooldowns
            .iter()
            .filter_map(|(key, until)| {
                key.strip_prefix(&prefix)
                    .map(|candidate| (candidate.to_string(), *until))
            })
            .collect()
    }

    fn bind_sticky(&self, scope: &str, session_key: &str, candidate: &str, now: Instant) {
        let mut bindings = self.sticky.lock().unwrap_or_else(|p| p.into_inner());
        bindings.retain(|_, binding| binding.expires_at > now);
        if bindings.len() >= STICKY_CAPACITY {
            if let Some(oldest) = bindings
                .iter()
                .min_by_key(|(_, binding)| binding.expires_at)
                .map(|(key, _)| key.clone())
            {
                bindings.remove(&oldest);
            }
        }
        bindings.insert(
            (scope.to_string(), session_key.to_string()),
            StickyBinding {
                candidate: candidate.to_string(),
                expires_at: now + STICKY_TTL,
            },
        );
    }
}

fn cooldown_key(scope: &str, candidate: &str) -> String {
    format!("{scope}\u{1}{candidate}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates() -> Vec<String> {
        vec![
            "key-a".to_string(),
            "key-b".to_string(),
            "key-c".to_string(),
        ]
    }

    #[test]
    fn strategy_names_are_canonical_and_validated() {
        for name in SCHEDULE_STRATEGIES {
            assert_eq!(
                ChannelScheduleStrategy::parse(name).map(|strategy| strategy.as_str()),
                Ok(name)
            );
        }
        assert_eq!(
            ChannelScheduleStrategy::parse("  Round_Robin  ").map(|strategy| strategy.as_str()),
            Ok("round_robin")
        );
        assert_eq!(schedule_strategy_or_default("unknown"), DEFAULT_SCHEDULE_STRATEGY);
        assert!(normalize_schedule_strategy("random-ish").is_err());
    }

    #[test]
    fn priority_always_returns_the_first_available_slot() {
        let router = CredentialSlotRouter::new();
        let slots = candidates();
        for _ in 0..3 {
            assert_eq!(
                router.select("demo", ChannelScheduleStrategy::Priority, None, &slots),
                Some("key-a".to_string())
            );
        }
        router.mark_cooldown("demo", "key-a", Duration::from_secs(30));
        assert_eq!(
            router.select("demo", ChannelScheduleStrategy::Priority, None, &slots),
            Some("key-b".to_string())
        );
    }

    #[test]
    fn fixed_holds_its_slot_until_it_becomes_unavailable() {
        let router = CredentialSlotRouter::new();
        let slots = candidates();
        assert_eq!(
            router.select("demo", ChannelScheduleStrategy::Fixed, None, &slots),
            Some("key-a".to_string())
        );
        // A second selection does not walk the list.
        assert_eq!(
            router.select("demo", ChannelScheduleStrategy::Fixed, None, &slots),
            Some("key-a".to_string())
        );
        router.mark_cooldown("demo", "key-a", Duration::from_secs(30));
        assert_eq!(
            router.select("demo", ChannelScheduleStrategy::Fixed, None, &slots),
            Some("key-b".to_string())
        );
        // The cursor moved: once a frees up again, b stays selected.
        router.mark_cooldown("demo", "key-a", Duration::ZERO);
        assert_eq!(
            router.select("demo", ChannelScheduleStrategy::Fixed, None, &slots),
            Some("key-b".to_string())
        );
    }

    #[test]
    fn round_robin_on_success_advances_only_after_success() {
        let router = CredentialSlotRouter::new();
        let slots = candidates();
        let select = |strategy| router.select("demo", strategy, None, &slots);
        assert_eq!(
            select(ChannelScheduleStrategy::RoundRobinOnSuccess),
            Some("key-a".to_string())
        );
        // Selecting again without a success keeps the same slot.
        assert_eq!(
            select(ChannelScheduleStrategy::RoundRobinOnSuccess),
            Some("key-a".to_string())
        );
        router.record_success(
            "demo",
            ChannelScheduleStrategy::RoundRobinOnSuccess,
            None,
            "key-a",
        );
        assert_eq!(
            select(ChannelScheduleStrategy::RoundRobinOnSuccess),
            Some("key-b".to_string())
        );
    }

    #[test]
    fn sticky_binds_the_session_and_rebinds_after_a_cooldown() {
        let router = CredentialSlotRouter::new();
        let slots = candidates();
        let first = router
            .select("demo", ChannelScheduleStrategy::Sticky, Some("s1"), &slots)
            .unwrap();
        for _ in 0..5 {
            assert_eq!(
                router.select("demo", ChannelScheduleStrategy::Sticky, Some("s1"), &slots),
                Some(first.clone())
            );
        }
        router.mark_cooldown("demo", &first, Duration::from_secs(30));
        let rebound = router
            .select("demo", ChannelScheduleStrategy::Sticky, Some("s1"), &slots)
            .unwrap();
        assert_ne!(rebound, first);
        router.mark_cooldown("demo", &first, Duration::ZERO);
        assert_eq!(
            router.select("demo", ChannelScheduleStrategy::Sticky, Some("s1"), &slots),
            Some(rebound),
            "the rebound slot stays bound to the session"
        );
    }

    #[test]
    fn clear_sticky_removes_one_session_binding_and_rejects_blank_keys() {
        let router = CredentialSlotRouter::new();
        let slots = candidates();
        router.record_success(
            "demo",
            ChannelScheduleStrategy::Sticky,
            Some("s1"),
            "key-b",
        );
        router.record_success(
            "demo",
            ChannelScheduleStrategy::Sticky,
            Some("s2"),
            "key-c",
        );

        assert!(!router.clear_sticky("", "s1"));
        assert!(!router.clear_sticky("demo", "   "));
        assert!(!router.clear_sticky("   ", "s1"));
        assert!(!router.clear_sticky("demo", "missing"));

        assert!(router.clear_sticky("demo", "s1"));
        assert!(!router.clear_sticky("demo", "s1"));
        // The other session keeps its binding; a cleared session starts fresh
        // (on a miss Sticky picks a random available candidate, never a stale one).
        assert_eq!(
            router.select("demo", ChannelScheduleStrategy::Sticky, Some("s2"), &slots),
            Some("key-c".to_string())
        );
    }

    #[test]
    fn cooling_slots_fall_back_to_the_soonest_recovery() {
        let router = CredentialSlotRouter::new();
        let slots = candidates();
        router.mark_cooldown("demo", "key-a", Duration::from_secs(10));
        router.mark_cooldown("demo", "key-b", Duration::from_secs(20));
        router.mark_cooldown("demo", "key-c", Duration::from_secs(30));
        // A cooldown left behind by a removed candidate must never be chosen.
        router.mark_cooldown("demo", "removed-key", Duration::from_secs(1));
        for strategy in [
            ChannelScheduleStrategy::RoundRobin,
            ChannelScheduleStrategy::Priority,
            ChannelScheduleStrategy::Fixed,
            ChannelScheduleStrategy::Sticky,
            ChannelScheduleStrategy::Random,
            ChannelScheduleStrategy::RoundRobinOnSuccess,
        ] {
            assert_eq!(
                router.select("demo", strategy, None, &slots),
                Some("key-a".to_string()),
                "{strategy:?} must fall back to the soonest recovery"
            );
        }
        assert!(router.is_cooling("demo", "key-b"));
        assert_eq!(router.cooling_down("demo").len(), 4);
    }
}
