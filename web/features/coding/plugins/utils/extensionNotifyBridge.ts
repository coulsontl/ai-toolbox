/**
 * Host side of the `extension.notify.send` bridge method.
 *
 * Plugin pages, extension tabs, inline panels and gateway widgets ask the host
 * to deliver a desktop notification through the shared notification channels.
 * This helper validates the optional text fields and forwards the request to
 * `plugins_page_bridge_notify_send`, leaving channel configuration and delivery
 * to Rust. Returning `null` lets each frame keep its own unknown-method error.
 */

import { sendPluginPageNotification } from '../../../../services/pluginsApi';
import { isPluginBridgeRecord, type PluginBridgeResponse } from './pluginBridge';

const NOTIFY_SEND_METHOD = 'extension.notify.send';

/**
 * Answer one `extension.notify.send` request, or `null` for any other method.
 */
export const handleExtensionNotifyBridgeRequest = async (
  pluginId: string,
  method: string,
  params: Record<string, unknown>,
): Promise<PluginBridgeResponse | null> => {
  if (method !== NOTIFY_SEND_METHOD) {
    return null;
  }
  const title = typeof params.title === 'string' ? params.title : undefined;
  const body = typeof params.body === 'string' ? params.body : undefined;
  const data = isPluginBridgeRecord(params.data) ? params.data : undefined;
  return {
    ok: true,
    result: await sendPluginPageNotification(pluginId, title, body, data),
  };
};
