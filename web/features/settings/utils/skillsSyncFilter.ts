/**
 * Pure helpers for the SSH/WSL Skills sync scope picker.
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
