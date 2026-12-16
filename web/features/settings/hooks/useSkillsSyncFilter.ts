/**
 * Local state + serialized persistence for the SSH/WSL Skills sync scope.
 *
 * Changes apply optimistically and persist through one promise chain so rapid
 * toggles cannot land out of order. The latest failed write rolls the UI back
 * to the last confirmed snapshot.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import type { SkillsSyncMode } from '@/types/sshsync';
import { normalizeSkillsSyncMode } from '@/features/settings/utils/skillsSyncFilter';

export interface SkillsSyncFilterConfigFields {
  skillsSyncFilterEnabled?: boolean;
  skillsSyncMode?: SkillsSyncMode | string | null;
  skillsSyncIds?: string[] | null;
}

interface SkillsSyncFilterState {
  filterEnabled: boolean;
  mode: SkillsSyncMode;
  skillIds: string[];
}

interface UseSkillsSyncFilterOptions {
  config: SkillsSyncFilterConfigFields | null;
  persist: (enabled: boolean, mode: SkillsSyncMode, skillIds: string[]) => Promise<void>;
  onPersistError?: (error: unknown) => void;
}

const stateFromConfig = (config: SkillsSyncFilterConfigFields | null): SkillsSyncFilterState => ({
  filterEnabled: config?.skillsSyncFilterEnabled ?? false,
  mode: normalizeSkillsSyncMode(config?.skillsSyncMode),
  skillIds: Array.isArray(config?.skillsSyncIds) ? [...config.skillsSyncIds] : [],
});

const areSameSkillIds = (left: string[], right: string[]): boolean =>
  left.length === right.length && left.every((id, index) => id === right[index]);

export function useSkillsSyncFilter({
  config,
  persist,
  onPersistError,
}: UseSkillsSyncFilterOptions) {
  const [state, setState] = useState<SkillsSyncFilterState>(() => stateFromConfig(config));
  const [saving, setSaving] = useState(false);

  const stateRef = useRef(state);
  const confirmedRef = useRef(state);
  const persistRef = useRef(persist);
  const onPersistErrorRef = useRef(onPersistError);

  persistRef.current = persist;
  onPersistErrorRef.current = onPersistError;

  const queueRef = useRef<Promise<void>>(Promise.resolve());
  const pendingCountRef = useRef(0);
  const latestRequestSeqRef = useRef(0);

  const applyOptimisticState = useCallback((next: SkillsSyncFilterState) => {
    stateRef.current = next;
    setState(next);
  }, []);

  // Adopt config values whenever the backend snapshot changes, but never
  // clobber optimistic updates while a patch is still in flight.
  useEffect(() => {
    if (!config || pendingCountRef.current > 0) {
      return;
    }

    const next = stateFromConfig(config);
    confirmedRef.current = next;
    const current = stateRef.current;
    if (
      current.filterEnabled === next.filterEnabled &&
      current.mode === next.mode &&
      areSameSkillIds(current.skillIds, next.skillIds)
    ) {
      return;
    }
    stateRef.current = next;
    setState(next);
  }, [config]);

  const enqueuePersist = useCallback((next: SkillsSyncFilterState): Promise<void> => {
    const seq = ++latestRequestSeqRef.current;
    pendingCountRef.current += 1;
    setSaving(true);

    const run = async () => {
      try {
        await persistRef.current(next.filterEnabled, next.mode, next.skillIds);
        confirmedRef.current = next;
      } catch (error) {
        if (seq === latestRequestSeqRef.current) {
          const rollback = confirmedRef.current;
          stateRef.current = rollback;
          setState(rollback);
        }
        onPersistErrorRef.current?.(error);
      } finally {
        pendingCountRef.current -= 1;
        if (pendingCountRef.current === 0) {
          setSaving(false);
        }
      }
    };

    const queued = queueRef.current.then(run, run);
    queueRef.current = queued;
    return queued;
  }, []);

  const setSkillsFilterEnabled = useCallback(
    (nextEnabled: boolean) => {
      const next: SkillsSyncFilterState = {
        ...stateRef.current,
        filterEnabled: nextEnabled,
      };
      applyOptimisticState(next);
      void enqueuePersist(next);
    },
    [applyOptimisticState, enqueuePersist],
  );

  const setSkillsScope = useCallback(
    (nextMode: SkillsSyncMode, nextSkillIds: string[]): Promise<void> => {
      const next: SkillsSyncFilterState = {
        ...stateRef.current,
        mode: normalizeSkillsSyncMode(nextMode),
        skillIds: [...nextSkillIds],
      };
      applyOptimisticState(next);
      return enqueuePersist(next);
    },
    [applyOptimisticState, enqueuePersist],
  );

  return {
    skillsFilterEnabled: state.filterEnabled,
    skillsSyncMode: state.mode,
    skillsSyncIds: state.skillIds,
    skillsFilterSaving: saving,
    setSkillsFilterEnabled,
    setSkillsScope,
  };
}
