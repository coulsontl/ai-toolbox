/**
 * Compatibility wrapper around `useSyncScopeFilter` for callers that only
 * manage the Skills sync scope. New code should use `useSyncScopeFilter`.
 */

import type { SkillsSyncMode } from '@/types/sshsync';
import { useSyncScopeFilter } from './useSyncScopeFilter';
import type { SyncScopeFilterConfigFields } from './useSyncScopeFilter';

export type SkillsSyncFilterConfigFields = SyncScopeFilterConfigFields;

interface UseSkillsSyncFilterOptions {
  config: SkillsSyncFilterConfigFields | null;
  persist: (enabled: boolean, mode: SkillsSyncMode, skillIds: string[]) => Promise<void>;
  onPersistError?: (error: unknown) => void;
}

const persistNoopMcp = async (): Promise<void> => {};

export function useSkillsSyncFilter({
  config,
  persist,
  onPersistError,
}: UseSkillsSyncFilterOptions) {
  const scope = useSyncScopeFilter({
    config,
    persistSkills: persist,
    persistMcp: persistNoopMcp,
    onPersistError: (error, kind) => {
      if (kind === 'skills') {
        onPersistError?.(error);
      }
    },
  });

  return {
    skillsFilterEnabled: scope.syncScopeEnabled,
    skillsSyncMode: scope.skillsSyncMode,
    skillsSyncIds: scope.skillsSyncIds,
    skillsFilterSaving: scope.skillsScopeSaving,
    setSkillsFilterEnabled: scope.setSyncScopeEnabled,
    setSkillsScope: scope.setSkillsScope,
  };
}
