import {
  isPluginRoutedProvider,
  normalizeGatewayApiFormat,
} from '../../shared/gateway/providerProtocol.ts';
import type {
  AgentProvider,
  AgentProviderMode,
} from '../../../../services/pluginAgentsApi';

/**
 * Does one plugin-agent provider have to go through the local gateway?
 *
 * Three independent reasons, in the order the card states them:
 *
 * 1. `gateway_only` — the agent only ever reads a gateway projection, so every
 *    provider is routed through the gateway.
 * 2. The row is plugin-backed (a plugin-center channel, or an endpoint the
 *    gateway wrote under `/plugin/<provider_id>`): its transport exists only
 *    inside the gateway's plugin bridge.
 * 3. The provider's API format differs from the protocol the manifest declares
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
): boolean {
  if (providerMode === 'gateway_only') {
    return true;
  }
  if (
    Boolean(provider.pluginProviderId)
    || isPluginRoutedProvider({ meta: provider.meta, baseUrl: provider.baseUrl })
  ) {
    return true;
  }
  const targetFormat = normalizeGatewayApiFormat(provider.apiFormat);
  const nativeFormat = normalizeGatewayApiFormat(gatewayProtocol);
  // Unknown formats fail safe to the gateway: a direct projection cannot
  // translate protocols, and the backend rejects forcing a direct restore.
  return !targetFormat || !nativeFormat || targetFormat !== nativeFormat;
}
