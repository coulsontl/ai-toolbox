/**
 * SSH Sync Types
 */

import type { WslDirectModuleStatus } from './wslsync';

/**
 * SSH connection preset
 */
export type SSHAuthMethod = 'key' | 'password' | 'none';

/**
 * Scope mode shared by SSH and WSL sync for Skills and MCP filters
 */
export type SkillsSyncMode = 'all' | 'include' | 'exclude';

/** Backwards-compatible alias describing a generic include/exclude scope. */
export type SyncScopeMode = SkillsSyncMode;

export interface SSHConnection {
  id: string;
  name: string;
  host: string;
  port: number;
  username: string;
  authMethod: SSHAuthMethod;
  password: string;
  privateKeyPath: string;
  privateKeyContent: string;
  passphrase: string;
  sortOrder: number;
}

/**
 * SSH file mapping (global, shared across all connections)
 */
export const DEFAULT_SSH_DIRECTORY_EXCLUDES = [
  '.git',
  '.venv',
  'venv',
  'node_modules',
  '__pycache__',
  '.pytest_cache',
  '.mypy_cache',
  'cache',
] as const;

export interface SSHFileMapping {
  id: string;
  name: string;
  module: string; // "opencode" | "claude" | "codex" | "grok" | "kimi" | "openclaw" | "geminicli"
  localPath: string;
  remotePath: string;
  enabled: boolean;
  isPattern: boolean;
  isDirectory: boolean;
  directoryExcludes: string[];
  cleanupPaths: string[];
}

/**
 * SSH sync configuration
 */
export interface SSHSyncConfig {
  enabled: boolean;
  activeConnectionId: string;
  syncMcp: boolean;
  syncSkills: boolean;
  fileMappings: SSHFileMapping[];
  connections: SSHConnection[];
  lastSyncTime?: string;
  lastSyncStatus: string; // "success" | "error" | "never"
  lastSyncError?: string;
  lastSyncWarnings?: string[];
  claudeRootPermissionFix: boolean;
  skillsSyncFilterEnabled: boolean;
  skillsSyncMode: SkillsSyncMode;
  skillsSyncIds: string[];
  mcpSyncMode: SkillsSyncMode;
  mcpSyncIds: string[];
  moduleStatuses: WslDirectModuleStatus[];
}

/**
 * SSH connection test result
 */
export interface SSHConnectionResult {
  connected: boolean;
  error?: string;
  serverInfo?: string;
  /** `posix` | `windows_cmd` | `windows_powershell` | `unknown` */
  shellKind?: string;
  /** Only probed for POSIX remotes. null/undefined means unknown. */
  isRoot?: boolean | null;
}

/**
 * SSH status result
 */
export interface SSHStatusResult {
  sshAvailable: boolean;
  activeConnectionName?: string;
  lastSyncTime?: string;
  lastSyncStatus: string;
  lastSyncError?: string;
  lastSyncWarnings?: string[];
}

/**
 * Result of a sync operation (reuse from WSL)
 */
export interface SyncResult {
  success: boolean;
  syncedFiles: string[];
  skippedFiles: string[];
  errors: string[];
  warnings?: string[];
}

/**
 * Sync progress event payload (reuse from WSL)
 */
export interface SyncProgress {
  phase: string;
  currentItem: string;
  current: number;
  total: number;
  message: string;
  currentFile?: string;
}
