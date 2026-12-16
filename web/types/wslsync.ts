/**
 * WSL Sync Types
 */

import type { SkillsSyncMode } from './sshsync';

export type { SyncScopeMode, SkillsSyncMode } from './sshsync';

/**
 * Single file mapping for WSL sync
 */
export interface FileMapping {
  id: string;
  name: string;
  module: string; // "opencode" | "claude" | "codex" | "grok" | "kimi" | "openclaw" | "geminicli"
  windowsPath: string;
  wslPath: string;
  enabled: boolean;
  isPattern: boolean;
  isDirectory: boolean;
  directoryExcludes: string[];
  cleanupPaths: string[];
}

export interface WslDirectModuleStatus {
  module: string;
  isWslDirect: boolean;
  reason?: string;
  sourcePath?: string;
  linuxPath?: string;
  linuxUserRoot?: string;
  distro?: string;
}

/**
 * WSL sync configuration
 */
export interface WSLSyncConfig {
  enabled: boolean;
  distro: string;
  /** Sync MCP configuration to WSL (default: true) */
  syncMcp: boolean;
  /** Sync Skills to WSL (default: true) */
  syncSkills: boolean;
  /** Whether the custom Skills/MCP sync scope is enabled */
  skillsSyncFilterEnabled: boolean;
  /** Skills sync scope mode: all | include | exclude */
  skillsSyncMode: SkillsSyncMode;
  /** Selected Skill ids for include/exclude mode */
  skillsSyncIds: string[];
  /** MCP sync scope mode: all | include | exclude */
  mcpSyncMode: SkillsSyncMode;
  /** Selected MCP server ids for include/exclude mode */
  mcpSyncIds: string[];
  fileMappings: FileMapping[];
  lastSyncTime?: string;
  lastSyncStatus: string; // "success" | "error" | "never"
  lastSyncError?: string;
  lastSyncWarnings?: string[];
  moduleStatuses: WslDirectModuleStatus[];
}

/**
 * Result of a sync operation
 */
export interface SyncResult {
  success: boolean;
  syncedFiles: string[];
  skippedFiles: string[];
  errors: string[];
  warnings?: string[];
}

/**
 * WSL detection result
 */
export interface WSLDetectResult {
  available: boolean;
  distros: string[];
  error?: string;
}

/**
 * WSL error result
 */
export interface WSLErrorResult {
  available: boolean;
  error?: string;
}

/**
 * WSL status result
 */
export interface WSLStatusResult {
  wslAvailable: boolean;
  lastSyncTime?: string;
  lastSyncStatus: string;
  lastSyncError?: string;
  lastSyncWarnings?: string[];
  moduleStatuses: WslDirectModuleStatus[];
}

/**
 * Sync progress event payload
 */
export interface SyncProgress {
  /** Current phase: "files" | "mcp" | "skills" */
  phase: string;
  /** Current item being processed */
  currentItem: string;
  /** Current item index (1-based) */
  current: number;
  /** Total items in this phase */
  total: number;
  /** Overall progress message */
  message: string;
  /** Current file being uploaded within the current item, when available */
  currentFile?: string;
}
