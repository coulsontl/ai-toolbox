/**
 * Prompt presets for one plugin CLI agent.
 *
 * Unlike the native `createGlobalPromptApi`, every command needs the agent id
 * because the records live in the dynamic `agent:<id>` scope. Commands are
 * registered in `plugins::invoke_handler`, not `lib.rs`.
 */

import { invoke } from '@tauri-apps/api/core';
import type { GlobalPromptApi } from '@/services/globalPromptApi';
import type {
  GlobalPromptConfig,
  GlobalPromptConfigInput,
} from '@/types/globalPrompt';

const AGENT_PROMPT_COMMANDS = {
  list: 'plugins_cli_prompt_configs_list',
  create: 'plugins_cli_prompt_config_create',
  update: 'plugins_cli_prompt_config_update',
  delete: 'plugins_cli_prompt_config_delete',
  apply: 'plugins_cli_prompt_config_apply',
  disable: 'plugins_cli_prompt_config_disable',
  reorder: 'plugins_cli_prompt_configs_reorder',
  saveLocal: 'plugins_cli_prompt_local_save',
} as const;

export const createAgentPromptApi = (agentId: string): GlobalPromptApi => ({
  listConfigs: () =>
    invoke<GlobalPromptConfig[]>(AGENT_PROMPT_COMMANDS.list, { agentId }),
  createConfig: (input: GlobalPromptConfigInput) =>
    invoke<GlobalPromptConfig>(AGENT_PROMPT_COMMANDS.create, { agentId, input }),
  updateConfig: (input: GlobalPromptConfigInput) =>
    invoke<GlobalPromptConfig>(AGENT_PROMPT_COMMANDS.update, { agentId, input }),
  deleteConfig: (id: string) =>
    invoke<void>(AGENT_PROMPT_COMMANDS.delete, { agentId, id }),
  applyConfig: (configId: string) =>
    invoke<void>(AGENT_PROMPT_COMMANDS.apply, { agentId, configId }),
  disableConfig: (configId: string) =>
    invoke<void>(AGENT_PROMPT_COMMANDS.disable, { agentId, configId }),
  reorderConfigs: (ids: string[]) =>
    invoke<void>(AGENT_PROMPT_COMMANDS.reorder, { agentId, ids }),
  saveLocalConfig: (input: GlobalPromptConfigInput) =>
    invoke<GlobalPromptConfig>(AGENT_PROMPT_COMMANDS.saveLocal, { agentId, input }),
});
