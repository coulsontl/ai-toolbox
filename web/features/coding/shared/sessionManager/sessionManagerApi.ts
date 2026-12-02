import { invoke } from '@tauri-apps/api/core';

import type {
  CodexCleanupOptions,
  CodexCleanupPreview,
  DeleteToolSessionResult,
  DeleteToolSessionsResult,
  ExportToolSessionsResult,
  SessionDetail,
  SessionListPage,
  SessionListLoadMode,
  SessionSourceMode,
  SessionSubagentMeta,
  SessionTimeRange,
  SessionToolRef,
  SessionExportFormat,
} from './types';

interface ListToolSessionsInput {
  tool: SessionToolRef;
  query?: string;
  pathFilter?: string;
  page?: number;
  pageSize?: number;
  forceRefresh?: boolean;
  sourceMode?: SessionSourceMode;
  loadMode?: SessionListLoadMode;
  timeRange?: SessionTimeRange;
}

const pendingListToolSessions = new Map<string, Promise<SessionListPage>>();

const buildListToolSessionsKey = (input: Required<ListToolSessionsInput>) => JSON.stringify(input);

export const listToolSessions = async ({
  tool,
  query,
  pathFilter,
  page = 1,
  pageSize = 10,
  forceRefresh = false,
  sourceMode = 'all',
  loadMode = 'auto',
  timeRange = 'all',
}: ListToolSessionsInput): Promise<SessionListPage> => {
  const input = {
    tool,
    query: query ?? '',
    pathFilter: pathFilter ?? '',
    page,
    pageSize,
    forceRefresh,
    sourceMode,
    loadMode,
    timeRange,
  };
  const pendingKey = buildListToolSessionsKey(input);
  const pendingRequest = pendingListToolSessions.get(pendingKey);
  if (pendingRequest) {
    return await pendingRequest;
  }

  const request = invoke<SessionListPage>('list_tool_sessions', {
    tool: input.tool,
    query: input.query || undefined,
    pathFilter: input.pathFilter || undefined,
    page: input.page,
    pageSize: input.pageSize,
    forceRefresh: input.forceRefresh,
    sourceMode: input.sourceMode,
    loadMode: input.loadMode,
    timeRange: input.timeRange === 'all' ? undefined : input.timeRange,
  }).finally(() => {
    pendingListToolSessions.delete(pendingKey);
  });
  pendingListToolSessions.set(pendingKey, request);
  return await request;
};

export const listToolSessionPaths = async (
  tool: SessionToolRef,
  limit = 200,
  forceRefresh = false,
): Promise<string[]> => {
  return await invoke<string[]>('list_tool_session_paths', {
    tool,
    limit,
    forceRefresh,
  });
};

export const getToolSessionDetail = async (
  tool: SessionToolRef,
  sourcePath: string,
): Promise<SessionDetail> => {
  return await invoke<SessionDetail>('get_tool_session_detail', {
    tool,
    sourcePath,
  });
};

export const listToolSessionSubagents = async (
  tool: SessionToolRef,
  sourcePath: string,
): Promise<SessionSubagentMeta[]> => {
  return await invoke<SessionSubagentMeta[]>('list_tool_session_subagents', {
    tool,
    sourcePath,
  });
};

export const getToolSubagentSessionDetail = async (
  tool: SessionToolRef,
  parentSourcePath: string,
  subagentSourcePath: string,
): Promise<SessionDetail> => {
  return await invoke<SessionDetail>('get_tool_subagent_session_detail', {
    tool,
    parentSourcePath,
    subagentSourcePath,
  });
};

export const deleteToolSession = async (
  tool: SessionToolRef,
  sourcePath: string,
  cleanup?: CodexCleanupOptions,
): Promise<DeleteToolSessionResult> => {
  return await invoke<DeleteToolSessionResult>('delete_tool_session', {
    tool,
    sourcePath,
    cleanup: cleanup ?? null,
  });
};

export const deleteToolSessions = async (
  tool: SessionToolRef,
  sourcePaths: string[],
  cleanup?: CodexCleanupOptions,
): Promise<DeleteToolSessionsResult> => {
  return await invoke<DeleteToolSessionsResult>('delete_tool_sessions', {
    tool,
    sourcePaths,
    cleanup: cleanup ?? null,
  });
};

/**
 * The Codex scratch residue a delete could also clean up.
 *
 * Read-only; an unavailable or failed preview simply means the confirmation
 * dialog shows no cleanup options.
 */
export const previewCodexSessionCleanup = async (
  tool: SessionToolRef,
  sourcePaths: string[],
): Promise<CodexCleanupPreview> => {
  return await invoke<CodexCleanupPreview>('preview_codex_session_cleanup', {
    tool,
    sourcePaths,
  });
};

export const exportToolSession = async (
  tool: SessionToolRef,
  sourcePath: string,
  exportPath: string,
  exportFormat: SessionExportFormat = 'ai_toolbox',
): Promise<void> => {
  await invoke('export_tool_session', {
    tool,
    sourcePath,
    exportPath,
    exportFormat,
  });
};

export const exportToolSessions = async (
  tool: SessionToolRef,
  sourcePaths: string[],
  exportDir: string,
  exportFormat: SessionExportFormat = 'ai_toolbox',
): Promise<ExportToolSessionsResult> => {
  return await invoke<ExportToolSessionsResult>('export_tool_sessions', {
    tool,
    sourcePaths,
    exportDir,
    exportFormat,
  });
};

export const importToolSession = async (
  tool: SessionToolRef,
  importPath: string,
): Promise<void> => {
  await invoke('import_tool_session', {
    tool,
    importPath,
  });
};

export const renameToolSession = async (
  tool: SessionToolRef,
  sourcePath: string,
  title: string,
): Promise<void> => {
  await invoke('rename_tool_session', {
    tool,
    sourcePath,
    title,
  });
};
