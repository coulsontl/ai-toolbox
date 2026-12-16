/**
 * Host side of the `window.aiToolbox.gateway` bridge.
 *
 * Gateway dashboard widget pages call `extension.gateway.<action>` through the
 * bundled `page_bridge.js`; this helper forwards each supported read-only
 * action to `plugins_page_bridge_gateway_stats`, leaving the `gateway:stats:read`
 * permission check and parameter validation to Rust. Returning `null` lets the
 * frame keep its own unknown-method error for non-gateway methods.
 */

import { queryPluginPageBridgeGatewayStats } from '../../../../services/pluginsApi';
import type { PluginBridgeResponse } from './pluginBridge';

const GATEWAY_METHOD_PREFIX = 'extension.gateway.';

const GATEWAY_STATS_ACTIONS = new Set([
  'summary',
  'trends',
  'providerStats',
  'modelStats',
  'projectStats',
  'summaryByCli',
]);

/**
 * Answer one `extension.gateway.*` request, or `null` for any other method.
 */
export const handleExtensionGatewayBridgeRequest = async (
  pluginId: string,
  method: string,
  params: Record<string, unknown>,
): Promise<PluginBridgeResponse | null> => {
  if (!method.startsWith(GATEWAY_METHOD_PREFIX)) {
    return null;
  }
  const action = method.slice(GATEWAY_METHOD_PREFIX.length);

  if (action === 'tools') {
    return {
      ok: true,
      result: await queryPluginPageBridgeGatewayStats(pluginId, 'tools', null),
    };
  }

  if (!GATEWAY_STATS_ACTIONS.has(action)) {
    return { ok: false, error: `unknown bridge method: ${method}` };
  }

  return {
    ok: true,
    result: await queryPluginPageBridgeGatewayStats(pluginId, action, params),
  };
};
