/**
 * Host side of the `window.aiToolbox.channels` bridge.
 *
 * The bundled `page_bridge.js` emits `channels.listQuotas` and
 * `channels.reportQuota`; older/explicit callers may use the
 * `extension.channels.*` prefix. Both shapes forward straight to the typed
 * page-bridge commands, leaving channel ownership and report validation to
 * Rust. Returning `null` lets each frame keep its own unknown-method error.
 */

import {
  listPluginPageBridgeChannelQuotas,
  reportPluginPageBridgeChannelQuota,
} from '../../../../services/pluginsApi';
import {
  isPluginBridgeRecord,
  requirePluginBridgeString,
  type PluginBridgeResponse,
} from './pluginBridge';

const CHANNELS_METHOD_PREFIXES = ['channels.', 'extension.channels.'] as const;

const channelsActionOf = (method: string): string | null => {
  for (const prefix of CHANNELS_METHOD_PREFIXES) {
    if (method.startsWith(prefix)) {
      return method.slice(prefix.length);
    }
  }
  return null;
};

/**
 * Answer one `channels.*` / `extension.channels.*` request, or `null` for any
 * other method.
 */
export const handleExtensionChannelsBridgeRequest = async (
  pluginId: string,
  method: string,
  params: Record<string, unknown>,
): Promise<PluginBridgeResponse | null> => {
  const action = channelsActionOf(method);
  if (!action) {
    return null;
  }

  switch (action) {
    case 'listQuotas':
      return {
        ok: true,
        result: await listPluginPageBridgeChannelQuotas(pluginId),
      };

    case 'reportQuota': {
      const channelId = requirePluginBridgeString(params.channelId);
      if (!channelId || !isPluginBridgeRecord(params.payload)) {
        return {
          ok: false,
          error: 'channels.reportQuota requires channelId and a payload object',
        };
      }
      return {
        ok: true,
        result: await reportPluginPageBridgeChannelQuota(
          pluginId,
          channelId,
          params.payload,
        ),
      };
    }

    default:
      return { ok: false, error: `unknown bridge method: ${method}` };
  }
};
