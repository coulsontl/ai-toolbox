/**
 * Local state + serialized persistence for the SSH/WSL custom Skills/MCP sync
 * scope.
 *
 * The outer switch (`skillsSyncFilterEnabled`) is persisted through the Skills
 * scope patch command, while MCP changes go through their own command. Each
 * side keeps an independent promise chain and optimistic snapshot so rapid
 * toggles on one side can never reorder the other side, and the latest failed
 * write only rolls back its own fields.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import type { SkillsSyncMode } from '@/types/sshsync';
import { normalizeSkillsSyncMode } from '@/features/settings/utils/skillsSyncFilter';

export interface SyncScopeFilterConfigFields {
  skillsSyncFilterEnabled?: boolean;
  skillsSyncMode?: SkillsSyncMode | string | null;
  skillsSyncIds?: string[] | null;
  mcpSyncMode?: SkillsSyncMode | string | null;
  mcpSyncIds?: string[] | null;
}

export type SyncScopePersistKind = 'skills' | 'mcp';

interface SyncScopeFilterState {
  filterEnabled: boolean;
  skillsMode: SkillsSyncMode;
  skillsIds: string[];
  mcpMode: SkillsSyncMode;
  mcpIds: string[];
}

interface SkillsFilterSnapshot {
  filterEnabled: boolean;
  mode: SkillsSyncMode;
  ids: string[];
}

interface McpFilterSnapshot {
  mode: SkillsSyncMode;
  ids: string[];
}

interface UseSyncScopeFilterOptions {
  config: SyncScopeFilterConfigFields | null;
  persistSkills: (enabled: boolean, mode: SkillsSyncMode, skillIds: string[]) => Promise<void>;
  persistMcp: (mode: SkillsSyncMode, serverIds: string[]) => Promise<void>;
  onPersistError?: (error: unknown, kind: SyncScopePersistKind) => void;
}

const stateFromConfig = (config: SyncScopeFilterConfigFields | null): SyncScopeFilterState => ({
  filterEnabled: config?.skillsSyncFilterEnabled ?? false,
  skillsMode: normalizeSkillsSyncMode(config?.skillsSyncMode),
  skillsIds: Array.isArray(config?.skillsSyncIds) ? [...config.skillsSyncIds] : [],
  mcpMode: normalizeSkillsSyncMode(config?.mcpSyncMode),
  mcpIds: Array.isArray(config?.mcpSyncIds) ? [...config.mcpSyncIds] : [],
});

const areSameIds = (left: ReadonlyArray<string>, right: ReadonlyArray<string>): boolean =>
  left.length === right.length && left.every((id, index) => id === right[index]);

export function useSyncScopeFilter({
  config,
  persistSkills,
  persistMcp,
  onPersistError,
}: UseSyncScopeFilterOptions) {
  const [state, setState] = useState<SyncScopeFilterState>(() => stateFromConfig(config));
  const [skillsSaving, setSkillsSaving] = useState(false);
  const [mcpSaving, setMcpSaving] = useState(false);

  const stateRef = useRef(state);
  const skillsConfirmedRef = useRef<SkillsFilterSnapshot>({
    filterEnabled: state.filterEnabled,
    mode: state.skillsMode,
    ids: state.skillsIds,
  });
  const mcpConfirmedRef = useRef<McpFilterSnapshot>({
    mode: state.mcpMode,
    ids: state.mcpIds,
  });

  const persistSkillsRef = useRef(persistSkills);
  const persistMcpRef = useRef(persistMcp);
  const onPersistErrorRef = useRef(onPersistError);
  persistSkillsRef.current = persistSkills;
  persistMcpRef.current = persistMcp;
  onPersistErrorRef.current = onPersistError;

  const skillsQueueRef = useRef<Promise<void>>(Promise.resolve());
  const skillsPendingCountRef = useRef(0);
  const skillsLatestRequestSeqRef = useRef(0);

  const mcpQueueRef = useRef<Promise<void>>(Promise.resolve());
  const mcpPendingCountRef = useRef(0);
  const mcpLatestRequestSeqRef = useRef(0);

  // Adopt config values whenever the backend snapshot changes, but never
  // clobber optimistic updates while a patch on that side is still in flight.
  useEffect(() => {
    if (!config) {
      return;
    }

    const next = stateFromConfig(config);
    const current = stateRef.current;
    let updated = current;

    if (skillsPendingCountRef.current === 0) {
      skillsConfirmedRef.current = {
        filterEnabled: next.filterEnabled,
        mode: next.skillsMode,
        ids: next.skillsIds,
      };
      if (
        current.filterEnabled !== next.filterEnabled ||
        current.skillsMode !== next.skillsMode ||
        !areSameIds(current.skillsIds, next.skillsIds)
      ) {
        updated = {
          ...updated,
          filterEnabled: next.filterEnabled,
          skillsMode: next.skillsMode,
          skillsIds: next.skillsIds,
        };
      }
    }

    if (mcpPendingCountRef.current === 0) {
      mcpConfirmedRef.current = {
        mode: next.mcpMode,
        ids: next.mcpIds,
      };
      if (updated.mcpMode !== next.mcpMode || !areSameIds(updated.mcpIds, next.mcpIds)) {
        updated = {
          ...updated,
          mcpMode: next.mcpMode,
          mcpIds: next.mcpIds,
        };
      }
    }

    if (updated !== current) {
      stateRef.current = updated;
      setState(updated);
    }
  }, [config]);

  const applyState = useCallback((next: SyncScopeFilterState) => {
    stateRef.current = next;
    setState(next);
  }, []);

  const enqueueSkillsPersist = useCallback((next: SkillsFilterSnapshot): Promise<void> => {
    const seq = ++skillsLatestRequestSeqRef.current;
    skillsPendingCountRef.current += 1;
    setSkillsSaving(true);

    const run = async () => {
      try {
        await persistSkillsRef.current(next.filterEnabled, next.mode, next.ids);
        skillsConfirmedRef.current = next;
      } catch (error) {
        if (seq === skillsLatestRequestSeqRef.current) {
          const rollback = skillsConfirmedRef.current;
          const current = stateRef.current;
          applyState({
            ...current,
            filterEnabled: rollback.filterEnabled,
            skillsMode: rollback.mode,
            skillsIds: rollback.ids,
          });
        }
        onPersistErrorRef.current?.(error, 'skills');
      } finally {
        skillsPendingCountRef.current -= 1;
        if (skillsPendingCountRef.current === 0) {
          setSkillsSaving(false);
        }
      }
    };

    const queued = skillsQueueRef.current.then(run, run);
    skillsQueueRef.current = queued;
    return queued;
  }, [applyState]);

  const enqueueMcpPersist = useCallback((next: McpFilterSnapshot): Promise<void> => {
    const seq = ++mcpLatestRequestSeqRef.current;
    mcpPendingCountRef.current += 1;
    setMcpSaving(true);

    const run = async () => {
      try {
        await persistMcpRef.current(next.mode, next.ids);
        mcpConfirmedRef.current = next;
      } catch (error) {
        if (seq === mcpLatestRequestSeqRef.current) {
          const rollback = mcpConfirmedRef.current;
          const current = stateRef.current;
          applyState({
            ...current,
            mcpMode: rollback.mode,
            mcpIds: rollback.ids,
          });
        }
        onPersistErrorRef.current?.(error, 'mcp');
      } finally {
        mcpPendingCountRef.current -= 1;
        if (mcpPendingCountRef.current === 0) {
          setMcpSaving(false);
        }
      }
    };

    const queued = mcpQueueRef.current.then(run, run);
    mcpQueueRef.current = queued;
    return queued;
  }, [applyState]);

  const setFilterEnabled = useCallback(
    (nextEnabled: boolean) => {
      const current = stateRef.current;
      applyState({
        ...current,
        filterEnabled: nextEnabled,
      });
      void enqueueSkillsPersist({
        filterEnabled: nextEnabled,
        mode: current.skillsMode,
        ids: current.skillsIds,
      });
    },
    [applyState, enqueueSkillsPersist],
  );

  const setSkillsScope = useCallback(
    (nextMode: SkillsSyncMode, nextSkillIds: string[]): Promise<void> => {
      const current = stateRef.current;
      const normalizedMode = normalizeSkillsSyncMode(nextMode);
      const nextIds = [...nextSkillIds];
      applyState({
        ...current,
        skillsMode: normalizedMode,
        skillsIds: nextIds,
      });
      return enqueueSkillsPersist({
        filterEnabled: current.filterEnabled,
        mode: normalizedMode,
        ids: nextIds,
      });
    },
    [applyState, enqueueSkillsPersist],
  );

  const setMcpScope = useCallback(
    (nextMode: SkillsSyncMode, nextMcpIds: string[]): Promise<void> => {
      const current = stateRef.current;
      const normalizedMode = normalizeSkillsSyncMode(nextMode);
      const nextIds = [...nextMcpIds];
      applyState({
        ...current,
        mcpMode: normalizedMode,
        mcpIds: nextIds,
      });
      return enqueueMcpPersist({
        mode: normalizedMode,
        ids: nextIds,
      });
    },
    [applyState, enqueueMcpPersist],
  );

  return {
    syncScopeEnabled: state.filterEnabled,
    skillsSyncMode: state.skillsMode,
    skillsSyncIds: state.skillsIds,
    skillsScopeSaving: skillsSaving,
    mcpSyncMode: state.mcpMode,
    mcpSyncIds: state.mcpIds,
    mcpScopeSaving: mcpSaving,
    setSyncScopeEnabled: setFilterEnabled,
    setSkillsScope,
    setMcpScope,
  };
}
