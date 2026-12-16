/**
 * Pure helpers for the SSH/WSL Skills and MCP sync scope picker.
 *
 * Kept free of React/Tauri imports so `node --test` can exercise them directly.
 */

import type { SkillsSyncMode } from '@/types/sshsync';

/** Minimal Skill shape needed by the picker logic. */
export interface SkillPickerSkill {
  id: string;
  name: string;
  description?: string | null;
  tags?: string[] | null;
  group_id?: string | null;
  management_enabled?: boolean;
}

export const SKILLS_GROUP_FILTER_ALL = 'all';
export const SKILLS_GROUP_FILTER_UNGROUPED = 'ungrouped';

export interface SkillsSyncCountSummary {
  syncedCount: number;
  selectedExistingCount: number;
  totalCount: number;
}

export function normalizeSkillsSyncMode(mode?: string | null): SkillsSyncMode {
  if (mode === 'include' || mode === 'exclude') {
    return mode;
  }
  return 'all';
}

export function computeEffectiveSkillSyncCount(
  allSkills: ReadonlyArray<{ id: string }>,
  mode: SkillsSyncMode,
  selectedIds: ReadonlyArray<string>,
): SkillsSyncCountSummary {
  const totalCount = allSkills.length;
  const existingIds = new Set(allSkills.map((skill) => skill.id));
  const selectedExisting = new Set<string>();
  for (const id of selectedIds) {
    if (existingIds.has(id)) {
      selectedExisting.add(id);
    }
  }
  const selectedExistingCount = selectedExisting.size;

  if (mode === 'include') {
    return { syncedCount: selectedExistingCount, selectedExistingCount, totalCount };
  }
  if (mode === 'exclude') {
    return {
      syncedCount: Math.max(0, totalCount - selectedExistingCount),
      selectedExistingCount,
      totalCount,
    };
  }
  return { syncedCount: totalCount, selectedExistingCount, totalCount };
}

/**
 * Resolve the group name shown for a Skill. Missing or stale group ids are
 * treated as ungrouped so the list badge and the group filter agree.
 */
export function resolveSkillGroupName(
  skill: Pick<SkillPickerSkill, 'group_id'>,
  groupsById: ReadonlyMap<string, string>,
): string | null {
  if (!skill.group_id) {
    return null;
  }
  return groupsById.get(skill.group_id) ?? null;
}

export function filterManagedSkillsForPicker<T extends SkillPickerSkill>(
  skills: ReadonlyArray<T>,
  groupsById: ReadonlyMap<string, string>,
  searchQuery: string,
  groupFilter: string,
): T[] {
  const keyword = searchQuery.trim().toLowerCase();

  return skills.filter((skill) => {
    const groupName = resolveSkillGroupName(skill, groupsById);

    if (groupFilter === SKILLS_GROUP_FILTER_UNGROUPED) {
      if (groupName !== null) {
        return false;
      }
    } else if (groupFilter !== SKILLS_GROUP_FILTER_ALL) {
      if (groupName === null || skill.group_id !== groupFilter) {
        return false;
      }
    }

    if (!keyword) {
      return true;
    }

    const searchableValues = [
      skill.name,
      skill.description ?? '',
      ...(skill.tags ?? []),
      groupName ?? '',
    ];
    return searchableValues.some((value) => value.toLowerCase().includes(keyword));
  });
}

/** Keep only existing ids, drop duplicates, and preserve the original order. */
export function pruneExistingSkillIds(
  currentIds: ReadonlyArray<string>,
  existingIds: ReadonlySet<string>,
): string[] {
  const result: string[] = [];
  const seen = new Set<string>();
  for (const id of currentIds) {
    if (!existingIds.has(id) || seen.has(id)) {
      continue;
    }
    seen.add(id);
    result.push(id);
  }
  return result;
}

export function toggleSkillIdsSelection(
  currentIds: ReadonlyArray<string>,
  targetId: string,
  existingIds: ReadonlySet<string>,
): string[] {
  const pruned = pruneExistingSkillIds(currentIds, existingIds);
  if (!existingIds.has(targetId)) {
    return pruned;
  }
  if (pruned.includes(targetId)) {
    return pruned.filter((id) => id !== targetId);
  }
  return [...pruned, targetId];
}

export function applyBatchSkillIdsSelection(
  currentIds: ReadonlyArray<string>,
  visibleIds: ReadonlyArray<string>,
  select: boolean,
  existingIds: ReadonlySet<string>,
): string[] {
  const pruned = pruneExistingSkillIds(currentIds, existingIds);

  if (!select) {
    const visibleSet = new Set(visibleIds);
    return pruned.filter((id) => !visibleSet.has(id));
  }

  const result = [...pruned];
  const seen = new Set(pruned);
  for (const id of visibleIds) {
    if (!existingIds.has(id) || seen.has(id)) {
      continue;
    }
    seen.add(id);
    result.push(id);
  }
  return result;
}

/** Minimal Skill group shape needed to build picker data. */
export interface SkillPickerGroup {
  id: string;
  name: string;
  sort_index: number;
}

/** Minimal MCP server shape needed by the picker logic. */
export interface McpPickerServer {
  id: string;
  name: string;
  server_type?: string | null;
  description?: string | null;
  tags?: string[] | null;
  user_group?: string | null;
  management_enabled?: boolean;
}

/** Minimal MCP group shape needed by the picker logic. */
export interface McpPickerGroup {
  id?: string;
  name: string;
  sort_index?: number;
}

/** Unified item rendered by the shared Skills/MCP scope picker. */
export interface SyncScopePickerItem {
  id: string;
  name: string;
  description?: string | null;
  tags?: string[] | null;
  /** Group key used by the group filter (group id for Skills, group name for MCP). */
  groupKey?: string | null;
  /** Display name for the group, or null when ungrouped. */
  groupName: string | null;
  /** Short type/protocol badge shown after the name (MCP: stdio/http/sse). */
  typeBadge?: string | null;
  /** False renders the shared "disabled" tag and keeps the item visible. */
  managementEnabled?: boolean;
}

/** Group option rendered in the shared group filter dropdown. */
export interface SyncScopeGroupOption {
  value: string;
  label: string;
}

export interface SyncScopePickerData {
  items: SyncScopePickerItem[];
  groupOptions: SyncScopeGroupOption[];
}

export function normalizeMcpGroupName(value?: string | null): string | null {
  const trimmed = value?.trim() ?? '';
  return trimmed ? trimmed : null;
}

/** Convert managed Skills + groups into the shared picker shape. */
export function buildSkillPickerData(
  skills: ReadonlyArray<SkillPickerSkill>,
  groups: ReadonlyArray<SkillPickerGroup>,
): SyncScopePickerData {
  const sortedGroups = [...groups].sort(
    (left, right) => left.sort_index - right.sort_index || left.name.localeCompare(right.name),
  );
  const groupsById = new Map(sortedGroups.map((group) => [group.id, group.name] as const));

  const items = skills.map((skill): SyncScopePickerItem => {
    const groupName = resolveSkillGroupName(skill, groupsById);
    return {
      id: skill.id,
      name: skill.name,
      description: skill.description ?? null,
      tags: skill.tags ?? [],
      groupKey: groupName !== null ? skill.group_id ?? null : null,
      groupName,
      typeBadge: null,
      managementEnabled: skill.management_enabled ?? true,
    };
  });

  const groupOptions = sortedGroups.map((group) => ({ value: group.id, label: group.name }));
  return { items, groupOptions };
}

/**
 * Convert managed MCP servers + groups into the shared picker shape.
 *
 * MCP servers store their group as free-text `user_group`, matched directly
 * against `group.name`. Managed group names plus any non-empty `user_group`
 * values not present in the managed groups become dropdown options; empty or
 * whitespace-only values are treated as ungrouped.
 */
export function buildMcpPickerData(
  servers: ReadonlyArray<McpPickerServer>,
  groups: ReadonlyArray<McpPickerGroup>,
): SyncScopePickerData {
  const sortedEntityGroups = [...groups].sort(
    (left, right) =>
      (left.sort_index ?? 0) - (right.sort_index ?? 0) || left.name.localeCompare(right.name),
  );

  const groupNames: string[] = [];
  const seenGroupNames = new Set<string>();
  for (const group of sortedEntityGroups) {
    const name = group.name.trim();
    if (!name || seenGroupNames.has(name)) {
      continue;
    }
    seenGroupNames.add(name);
    groupNames.push(name);
  }

  const extraGroupNames = new Set<string>();
  for (const server of servers) {
    const name = normalizeMcpGroupName(server.user_group);
    if (name && !seenGroupNames.has(name)) {
      extraGroupNames.add(name);
    }
  }
  for (const name of [...extraGroupNames].sort((left, right) => left.localeCompare(right))) {
    groupNames.push(name);
  }

  const items = servers.map((server): SyncScopePickerItem => {
    const groupName = normalizeMcpGroupName(server.user_group);
    return {
      id: server.id,
      name: server.name,
      description: server.description ?? null,
      tags: server.tags ?? [],
      groupKey: groupName,
      groupName,
      typeBadge: server.server_type ?? null,
      managementEnabled: server.management_enabled ?? true,
    };
  });

  const groupOptions = groupNames.map((name) => ({ value: name, label: name }));
  return { items, groupOptions };
}

/** Filter unified picker items by group filter and free-text query. */
export function filterScopeItemsForPicker<T extends SyncScopePickerItem>(
  items: ReadonlyArray<T>,
  searchQuery: string,
  groupFilter: string,
): T[] {
  const keyword = searchQuery.trim().toLowerCase();

  return items.filter((item) => {
    if (groupFilter === SKILLS_GROUP_FILTER_UNGROUPED) {
      if (item.groupName !== null) {
        return false;
      }
    } else if (groupFilter !== SKILLS_GROUP_FILTER_ALL) {
      if (item.groupKey === null || item.groupKey !== groupFilter) {
        return false;
      }
    }

    if (!keyword) {
      return true;
    }

    const searchableValues = [
      item.name,
      item.description ?? '',
      ...(item.tags ?? []),
      item.groupName ?? '',
      item.typeBadge ?? '',
    ];
    return searchableValues.some((value) => value.toLowerCase().includes(keyword));
  });
}
