/**
 * Host side of the `window.aiToolbox.tasks` bridge.
 *
 * Both `PluginPageFrame` and `ExtensionTabFrame` answer the same task methods;
 * this helper validates the message shape, forwards one typed command per
 * method and leaves every permission/ownership decision to Rust. It returns
 * `null` when the method is not a task method so the caller can keep its own
 * unknown-method error.
 */

import {
  completeBridgePluginTaskEvent,
  getBridgePluginTask,
  listBridgePluginTaskRuns,
  listBridgePluginTasks,
  registerBridgePluginTask,
  runBridgePluginTask,
  stopBridgePluginTask,
  unregisterBridgePluginTask,
  updateBridgePluginTask,
  type BridgeTaskRegisterInput,
  type PluginTaskOutcome,
  type PluginTaskPatchInput,
} from '@/services';
import {
  isPluginBridgeRecord,
  requirePluginBridgeString,
  type PluginBridgeResponse,
} from './pluginBridge';

const TASK_METHOD_PREFIX = 'extension.tasks.';

interface TaskBridgeContext {
  /** Tab/page id used when an event task omits its target. */
  tabId?: string;
}

const readLimit = (value: unknown): number | undefined => {
  const parsed = typeof value === 'number' ? value : Number(value);
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : undefined;
};

/**
 * Answer one `extension.tasks.*` request, or `null` for any other method.
 */
export const handleExtensionTaskBridgeRequest = async (
  pluginId: string,
  method: string,
  params: Record<string, unknown>,
  context: TaskBridgeContext = {},
): Promise<PluginBridgeResponse | null> => {
  if (!method.startsWith(TASK_METHOD_PREFIX)) {
    return null;
  }

  switch (method) {
    case 'extension.tasks.list':
      return { ok: true, result: await listBridgePluginTasks(pluginId) };

    case 'extension.tasks.get': {
      const taskId = requirePluginBridgeString(params.taskId);
      if (!taskId) {
        return { ok: false, error: 'extension.tasks.get requires a taskId' };
      }
      return { ok: true, result: await getBridgePluginTask(pluginId, taskId) };
    }

    case 'extension.tasks.register': {
      if (!isPluginBridgeRecord(params.spec)) {
        return { ok: false, error: 'extension.tasks.register requires a spec object' };
      }
      // Rust validates every field; the page only supplies a raw object.
      const spec = { ...params.spec } as unknown as BridgeTaskRegisterInput;
      // The bridge API defaults to the `event` runner; an event task with no
      // tab target naturally belongs to the tab that registered it.
      if ((!spec.runner || spec.runner === 'event') && !spec.tabId && context.tabId) {
        spec.tabId = context.tabId;
      }
      return { ok: true, result: await registerBridgePluginTask(pluginId, spec) };
    }

    case 'extension.tasks.update': {
      const taskId = requirePluginBridgeString(params.taskId);
      if (!taskId || !isPluginBridgeRecord(params.patch)) {
        return {
          ok: false,
          error: 'extension.tasks.update requires taskId and a patch object',
        };
      }
      return {
        ok: true,
        result: await updateBridgePluginTask(
          pluginId,
          taskId,
          params.patch as PluginTaskPatchInput,
        ),
      };
    }

    case 'extension.tasks.unregister': {
      const taskId = requirePluginBridgeString(params.taskId);
      if (!taskId) {
        return { ok: false, error: 'extension.tasks.unregister requires a taskId' };
      }
      await unregisterBridgePluginTask(pluginId, taskId);
      return { ok: true, result: { ok: true } };
    }

    case 'extension.tasks.run': {
      const taskId = requirePluginBridgeString(params.taskId);
      if (!taskId) {
        return { ok: false, error: 'extension.tasks.run requires a taskId' };
      }
      return { ok: true, result: await runBridgePluginTask(pluginId, taskId) };
    }

    case 'extension.tasks.stop': {
      const taskId = requirePluginBridgeString(params.taskId);
      if (!taskId) {
        return { ok: false, error: 'extension.tasks.stop requires a taskId' };
      }
      await stopBridgePluginTask(pluginId, taskId);
      return { ok: true, result: { ok: true } };
    }

    case 'extension.tasks.runs': {
      const taskId = requirePluginBridgeString(params.taskId);
      if (!taskId) {
        return { ok: false, error: 'extension.tasks.runs requires a taskId' };
      }
      return {
        ok: true,
        result: await listBridgePluginTaskRuns(pluginId, taskId, readLimit(params.limit)),
      };
    }

    case 'extension.tasks.completeEvent': {
      const runId = requirePluginBridgeString(params.runId);
      if (!runId || !isPluginBridgeRecord(params.outcome)) {
        return {
          ok: false,
          error: 'extension.tasks.completeEvent requires runId and an outcome object',
        };
      }
      await completeBridgePluginTaskEvent(
        pluginId,
        runId,
        params.outcome as unknown as PluginTaskOutcome,
      );
      return { ok: true, result: { ok: true } };
    }

    default:
      return { ok: false, error: `unknown bridge method: ${method}` };
  }
};
