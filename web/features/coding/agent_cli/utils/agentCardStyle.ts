import type {
  AgentCardStyle,
  AgentProviderMode,
} from '@/services/pluginAgentsApi';

/**
 * Resolve which shared card style a plugin CLI actually renders.
 *
 * `ui.cardStyle` is the manifest's visual preference, but `OpenCodeStyleCard`
 * deliberately has **no** header apply / gateway action: it belongs to
 * `multi_catalog` CLIs, where "which channel is active" is expressed per model
 * row instead of by applying a provider. A third-party plugin that declares
 * `providers.mode: "single_active"` (or `"gateway_only"`) together with
 * `ui.cardStyle: "opencode"` would therefore lose every 应用 / 应用并代理 /
 * 恢复直连 button.
 *
 * For those two apply modes the card falls back to `CodexStyleCard`: "model
 * catalog + one active provider" is exactly its documented shape, and it owns
 * the header actions the mode requires. `multi_catalog` keeps the OpenCode
 * style, and `claude` / `codex` are never rewritten.
 */
export function resolveAgentCardStyle(
  declaredStyle: AgentCardStyle,
  providerMode: AgentProviderMode,
): AgentCardStyle {
  if (declaredStyle === 'opencode' && providerMode !== 'multi_catalog') {
    return 'codex';
  }
  return declaredStyle;
}
