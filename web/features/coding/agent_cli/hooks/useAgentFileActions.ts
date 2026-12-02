import React from 'react';
import { App } from 'antd';
import { useTranslation } from 'react-i18next';
import { revealItemInDir } from '@tauri-apps/plugin-opener';
import {
  previewAgentConfig,
  type AgentCliInfo,
  type AgentConfigPreview,
} from '@/services/pluginAgentsApi';

export interface UseAgentFileActionsOptions {
  agentId: string;
  agent: AgentCliInfo | null;
}

/**
 * The page header's file actions and the read-only preview modal state.
 *
 * "Open folder" uses the host-resolved absolute `resolvedPath`; the display
 * `path` may contain `~` and is not a valid filesystem target.
 */
export function useAgentFileActions({ agentId, agent }: UseAgentFileActionsOptions) {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const [previewOpen, setPreviewOpen] = React.useState(false);
  const [previewFiles, setPreviewFiles] = React.useState<AgentConfigPreview[]>([]);
  const [previewBusy, setPreviewBusy] = React.useState(false);

  const primaryFile = agent?.files.find((file) => file.primary) ?? agent?.files[0];

  const handleOpenPreview = async () => {
    setPreviewFiles([]);
    setPreviewOpen(true);
    setPreviewBusy(true);
    try {
      setPreviewFiles(await previewAgentConfig(agentId));
    } catch (error) {
      setPreviewOpen(false);
      message.error(t('agentCli.previewLoadFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      setPreviewBusy(false);
    }
  };

  const openPrimaryFileFolder = () => {
    if (!primaryFile) {
      return;
    }
    const target = primaryFile.exists
      ? primaryFile.resolvedPath
      // A missing config has no entry to reveal; open the directory that would
      // hold it so the user can see whether the app ever created one.
      : primaryFile.resolvedPath.replace(/[\\/][^\\/]+$/, '');
    void revealItemInDir(target).catch((error: unknown) => {
      message.error(error instanceof Error ? error.message : String(error));
    });
  };

  return {
    primaryFile,
    previewOpen,
    previewFiles,
    previewBusy,
    handleOpenPreview,
    closePreview: () => setPreviewOpen(false),
    openPrimaryFileFolder,
  };
}
