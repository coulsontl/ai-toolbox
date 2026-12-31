import {
  isPluginRoutedProvider,
  normalizeGatewayApiFormat,
} from '../../shared/gateway/providerProtocol.ts';
import type {
  AgentProvider,
  AgentProviderMode,
} from '../../../../services/pluginAgentsApi';

/** Built-in profiles whose channel only works inside the gateway runtime. */
const GATEWAY_REQUIRED_PROFILES = new Set(['github_copilot']);

const asRecord = (value: unknown): Record<string, unknown> | null =>
  value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;

const normalizedProfileId = (value: unknown): string | undefined => {
  if (typeof value !== 'string') {
    return undefined;
  }
  const normalized = value.trim().toLowerCase();
  return normalized || undefined;
};

/**
 * Whether the provider names a built-in channel that can only run through the
 * gateway (e.g. GitHub Copilot, whose token exchange and header injection live
 * in the gateway runtime). Reads the explicit profile reference first and then
 * the legacy `providerType` fields, matching the backend's gateway check.
 */
export function isGatewayRequiredProfile(
  meta?: Record<string, unknown> | null,
): boolean {
  if (!meta) {
    return false;
  }
  const camelProfile = asRecord(meta.gatewayProfile);
  const snakeProfile = asRecord(meta.gateway_profile);
  const candidates = [
    camelProfile?.profileId,
    camelProfile?.profile_id,
    snakeProfile?.profileId,
    snakeProfile?.profile_id,
    meta.providerType,
    meta.provider_type,
  ];
  return candidates.some((candidate) => {
    const profile = normalizedProfileId(candidate);
    return profile !== undefined && GATEWAY_REQUIRED_PROFILES.has(profile);
  });
}

/**
 * Whether the base URL's last path segment is a version segment other than
 * `v1` (e.g. `.../api/coding/paas/v4`). A direct chat projection only appends
 * `/v1`, which would turn such a base URL into `.../v4/v1/chat/completions`;
 * those channels must stay on the gateway. Non-version tails such as `v2ray`
 * or bare hosts are ignored.
 */
export function hasNonV1VersionPathSegment(baseUrl?: string | null): boolean {
  const trimmed = baseUrl?.trim();
  if (!trimmed) {
    return false;
  }
  let pathname: string;
  try {
    pathname = new URL(trimmed).pathname;
  } catch {
    return false;
  }
  const segments = pathname.replace(/\/+$/, '').split('/').filter(Boolean);
  const lastSegment = segments[segments.length - 1];
  if (!lastSegment || !/^v\d+$/i.test(lastSegment)) {
    return false;
  }
  return lastSegment.toLowerCase() !== 'v1';
}

/** Whether the provider points at a raw full URL (`##` suffix or meta flag). */
export function isRawFullUrlProvider(
  baseUrl?: string | null,
  meta?: Record<string, unknown> | null,
): boolean {
  if (baseUrl?.trim().endsWith('##')) {
    return true;
  }
  return meta?.isFullUrl === true || meta?.is_full_url === true;
}

/**
 * Does one plugin-agent provider have to go through the local gateway?
 *
 * Independent reasons, in the order the card states them:
 *
 * 1. `gateway_only` — the agent only ever reads a gateway projection, so every
 *    provider is routed through the gateway.
 * 2. The row is plugin-backed (a plugin-center channel, or an endpoint the
 *    gateway wrote under `/plugin/<provider_id>`): its transport exists only
 *    inside the gateway's plugin bridge.
 * 3. A channel the direct projection cannot serve even when the protocol
 *    matches: gateway-required profiles (GitHub Copilot), raw full URLs
 *    (`##` / `isFullUrl`) and, for `openai_chat` agents, a base URL whose last
 *    path segment is a non-`v1` version (`.../paas/v4`) that the direct
 *    projection's `/v1` suffix would break.
 * 4. The provider's API format differs from the protocol the manifest declares
 *    (`gateway.protocol`). `openai_chat` ≡ `chat`, `openai_responses` ≡
 *    `responses`, and `anthropic` / `gemini` map one-to-one, so the shared
 *    normalizer decides the comparison.
 *
 * An unrecognized format on either side is treated as "needs the gateway": a
 * direct projection cannot translate protocols, and the backend's
 * `agent_provider_needs_gateway` makes the same conservative call (it also
 * refuses a forced direct restore). Assuming direct there would let the UI
 * offer a button the backend rejects.
 *
 * With `single_active` and a matching protocol the provider can be applied
 * directly (`useGateway: false`). This is the same question the Codex card asks
 * `codexProviderNeedsGatewayProxy`; keeping it out of the card makes it
 * testable and keeps both layouts on one answer.
 */
export function agentProviderNeedsGatewayProxy(
  provider: AgentProvider,
  providerMode: AgentProviderMode,
  gatewayProtocol: string,
  rootCompatEnabled = false,
): boolean {
  if (providerMode === 'gateway_only') {
    return true;
  }
  if (
    Boolean(provider.pluginProviderId)
    || isPluginRoutedProvider({
      meta: provider.meta,
      baseUrl: provider.baseUrl,
      rootCompatEnabled,
    })
  ) {
    return true;
  }
  if (
    isGatewayRequiredProfile(provider.meta)
    || isRawFullUrlProvider(provider.baseUrl, provider.meta)
  ) {
    return true;
  }
  const targetFormat = normalizeGatewayApiFormat(provider.apiFormat);
  const nativeFormat = normalizeGatewayApiFormat(gatewayProtocol);
  if (nativeFormat === 'openai_chat' && hasNonV1VersionPathSegment(provider.baseUrl)) {
    return true;
  }
  // Unknown formats fail safe to the gateway: a direct projection cannot
  // translate protocols, and the backend rejects forcing a direct restore.
  return !targetFormat || !nativeFormat || targetFormat !== nativeFormat;
}
