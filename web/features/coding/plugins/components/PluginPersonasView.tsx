import React from 'react';
import { App, Checkbox, Input, Select, Spin, Switch, Tooltip } from 'antd';
import { listen } from '@tauri-apps/api/event';
import {
  Check,
  CheckSquare,
  CircleAlert,
  Plus,
  RefreshCw,
  Search,
  SlidersHorizontal,
  Trash2,
  Upload,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useRuntimeStore } from '@/stores/runtimeStore';
import {
  deletePersona,
  deletePersonasBatch,
  getPersonaSettings,
  listPersonas,
  savePersonaSettings,
  upsertPersona,
  type PersonaApplyTarget,
  type PersonaMode,
  type PersonaRecord,
  type PersonaSettings,
  type PersonaSyncWarningPayload,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  countPersonaPromptSyncTargets,
  filterPersonas,
  findPersonaOverrideReferrers,
  formatGlobListInput,
  formatPersonaScopeSummary,
  isValidPersonaId,
  parseGlobListInput,
  parsePersonaFrontmatter,
  personaApplyTargetLabel,
  personaModeDescription,
  personaModeLabel,
  summarizePersonaBatchDelete,
  type PersonaFrontmatter,
} from '../utils/personaHelpers';
import ImportPersonaModal from './ImportPersonaModal';
import PersonaEditorDrawer, {
  EMPTY_PERSONA_DRAFT,
  personaDraftFromRecord,
  type PersonaDraft,
} from './PersonaEditorDrawer';
import PersonaPreviewModal from './PersonaPreviewModal';
import PersonaPushToCliModal from './PersonaPushToCliModal';
import PersonaScopeDrawer from './PersonaScopeDrawer';
import styles from './PluginPersonasView.module.less';

interface PluginPersonasViewProps {
  /** The personas tab is the active, visible management stage. */
  active: boolean;
  /** Parent refresh counter; a change re-reads personas and settings. */
  refreshKey: number;
  onPersonasCountChange: (count: number) => void;
}

const SEARCH_DEBOUNCE_MS = 150;
const SILENT_REFRESH_DEBOUNCE_MS = 150;

const PERSONA_MODES: PersonaMode[] = ['replace', 'strict', 'append', 'off'];

const PERSONA_APPLY_TARGETS: PersonaApplyTarget[] = ['gateway_only', 'gateway_and_prompts'];

/**
 * Keep the persona-apply choice when the backend reply predates those fields.
 *
 * The save command returns the full stored settings object; until it echoes
 * `applyTarget` / `syncPromptClis`, a plain `setSettings(saved)` would reset the
 * just-chosen value. Prefer the backend value when present, otherwise keep the
 * local one.
 */
const mergePersonaApplySettings = (
  saved: PersonaSettings,
  previous: PersonaSettings,
): PersonaSettings => ({
  ...saved,
  applyTarget: saved.applyTarget ?? previous.applyTarget,
  syncPromptClis: saved.syncPromptClis ?? previous.syncPromptClis,
});

const PluginPersonasView: React.FC<PluginPersonasViewProps> = ({
  active,
  refreshKey,
  onPersonasCountChange,
}) => {
  const { t } = useTranslation();
  const supportsTray = useRuntimeStore((state) => state.capabilities.supportsTray);
  const { message, modal } = App.useApp();

  const [personas, setPersonas] = React.useState<PersonaRecord[]>([]);
  const [settings, setSettings] = React.useState<PersonaSettings | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [searchInput, setSearchInput] = React.useState('');
  const [search, setSearch] = React.useState('');
  const [selectedId, setSelectedId] = React.useState<string | null>(null);
  const [draft, setDraft] = React.useState<PersonaDraft>(EMPTY_PERSONA_DRAFT);
  const [isNew, setIsNew] = React.useState(false);
  const [editorOpen, setEditorOpen] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [deleting, setDeleting] = React.useState(false);
  const [selectionMode, setSelectionMode] = React.useState(false);
  const [checkedIds, setCheckedIds] = React.useState<Set<string>>(() => new Set());
  const [batchDeleting, setBatchDeleting] = React.useState(false);
  const [busySettingKey, setBusySettingKey] = React.useState<string | null>(null);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [frontmatterHint, setFrontmatterHint] = React.useState<PersonaFrontmatter | null>(null);
  // Dismissing the hint suppresses re-detection until this editing session
  // ends, so typing or pasting more of the same body never reopens the bar.
  const [frontmatterIgnored, setFrontmatterIgnored] = React.useState(false);
  const [scopeOpen, setScopeOpen] = React.useState(false);
  const [importOpen, setImportOpen] = React.useState(false);
  const [pushOpen, setPushOpen] = React.useState(false);
  const [previewOpen, setPreviewOpen] = React.useState(false);
  const [advancedOpen, setAdvancedOpen] = React.useState(false);

  // Event handlers registered once must see the latest in-flight setting save.
  const busySettingKeyRef = React.useRef<string | null>(null);
  busySettingKeyRef.current = busySettingKey;
  // A load that started before a local write must not apply its stale
  // snapshot when it resolves after the write; this is what made the active
  // persona appear to jump back to the previous value.
  const localWriteSeqRef = React.useRef(0);

  const resetFrontmatterHint = React.useCallback(() => {
    setFrontmatterHint(null);
    setFrontmatterIgnored(false);
  }, []);

  const selectedRecord = React.useMemo(
    () => personas.find((persona) => persona.id === selectedId) ?? null,
    [personas, selectedId],
  );

  const dirty = React.useMemo(() => {
    if (isNew) {
      return Boolean(
        draft.id.trim()
        || draft.name.trim()
        || draft.description.trim()
        || draft.body.trim()
        || draft.harnessText.trim()
        || draft.modelText.trim()
        || draft.sortOrder !== null,
      );
    }
    if (!selectedRecord) {
      return false;
    }
    return (
      draft.id !== selectedRecord.id
      || draft.name !== selectedRecord.name
      || draft.description !== selectedRecord.description
      || draft.body !== selectedRecord.body
      || (draft.sortOrder ?? null) !== (selectedRecord.sortOrder ?? null)
      || draft.harnessText !== formatGlobListInput(selectedRecord.harness)
      || draft.modelText !== formatGlobListInput(selectedRecord.model)
    );
  }, [draft, isNew, selectedRecord]);

  React.useEffect(() => {
    const timer = window.setTimeout(() => setSearch(searchInput.trim()), SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [searchInput]);

  // Keep the sidebar badge in sync with every local mutation and reload.
  React.useEffect(() => {
    if (loading && personas.length === 0) {
      return;
    }
    onPersonasCountChange(personas.length);
  }, [loading, onPersonasCountChange, personas]);

  const loadAll = React.useCallback(async (mode: 'initial' | 'manual' | 'silent') => {
    if (mode === 'manual') {
      setRefreshing(true);
    } else if (mode === 'initial') {
      setLoading(true);
    }
    const writeSeq = localWriteSeqRef.current;
    const [personasResult, settingsResult] = await Promise.allSettled([
      listPersonas(),
      getPersonaSettings(),
    ]);
    const stale = localWriteSeqRef.current !== writeSeq;

    if (personasResult.status === 'fulfilled') {
      if (!stale) {
        setPersonas(personasResult.value);
        setLoadError(null);
      }
    } else {
      setLoadError(formatPluginError(personasResult.reason));
    }
    if (settingsResult.status === 'fulfilled' && !stale) {
      const freshSettings = settingsResult.value;
      setSettings((current) => (
        current ? mergePersonaApplySettings(freshSettings, current) : freshSettings
      ));
    }

    if (mode === 'manual') {
      if (personasResult.status === 'fulfilled') {
        message.success(t('plugins.page.notice.refreshed'));
      } else {
        message.error(t('plugins.personas.editor.loadFailed', {
          error: formatPluginError(personasResult.reason),
        }));
      }
      setRefreshing(false);
    } else if (mode === 'initial') {
      setLoading(false);
    }
  }, [message, t]);

  React.useEffect(() => {
    if (!active) {
      return;
    }
    void loadAll('initial');
  }, [active, loadAll, refreshKey]);

  // Tray actions and other views can change personas; refresh silently while
  // this tab is visible without touching the in-progress draft. A short
  // debounce collapses the save echo (`config-changed` + `plugins-updated`),
  // and a save in flight skips the refresh so a lagging event cannot snap the
  // just-changed setting back to its previous value.
  React.useEffect(() => {
    if (!active) {
      return;
    }
    let disposed = false;
    let refreshTimer: number | undefined;
    const stops: Array<() => void> = [];
    const scheduleSilentRefresh = () => {
      window.clearTimeout(refreshTimer);
      refreshTimer = window.setTimeout(() => {
        if (disposed || busySettingKeyRef.current) {
          return;
        }
        void loadAll('silent');
      }, SILENT_REFRESH_DEBOUNCE_MS);
    };
    const subscribe = (promise: Promise<() => void>) => {
      void promise.then((stop) => {
        if (disposed) {
          stop();
          return;
        }
        stops.push(stop);
      }).catch(() => undefined);
    };
    subscribe(listen<{ updatedIds?: string[] }>('plugins-updated', () => {
      scheduleSilentRefresh();
    }));
    subscribe(listen<string>('config-changed', (event) => {
      if (event.payload === 'plugins') {
        scheduleSilentRefresh();
      }
    }));
    return () => {
      disposed = true;
      window.clearTimeout(refreshTimer);
      for (const stop of stops) {
        stop();
      }
    };
  }, [active, loadAll]);

  // Automatic prompt sync failures must not be swallowed. This listener stays
  // mounted while the keep-alive stage is hidden because tray switches can
  // trigger the sync from another tab.
  React.useEffect(() => {
    let disposed = false;
    let stop: (() => void) | undefined;
    listen<PersonaSyncWarningPayload>('persona-sync-warning', (event) => {
      const failed = event.payload?.failed ?? [];
      if (failed.length === 0) {
        return;
      }
      const tools = failed
        .map((item) => item.displayName || item.cliKey)
        .filter(Boolean)
        .join(', ');
      message.warning({
        key: 'persona-sync-warning',
        content: t('plugins.personas.syncWarning.partial', {
          count: failed.length,
          tools,
        }),
      });
    }).then((unlisten) => {
      if (disposed) {
        unlisten();
      } else {
        stop = unlisten;
      }
    }).catch(() => undefined);
    return () => {
      disposed = true;
      stop?.();
    };
  }, [message, t]);

  // Portal dialogs would stay on screen while this keep-alive stage is hidden.
  React.useEffect(() => {
    if (active) {
      return;
    }
    setEditorOpen(false);
    setScopeOpen(false);
    setImportOpen(false);
    setPushOpen(false);
    setPreviewOpen(false);
    setSelectionMode(false);
    setCheckedIds(new Set());
  }, [active]);

  // Open on the active persona after the initial read (or after a deletion).
  React.useEffect(() => {
    if (isNew || selectedId || personas.length === 0) {
      return;
    }
    const initial = personas.find((persona) => persona.id === settings?.activePersonaId)
      ?? personas[0];
    setSelectedId(initial.id);
    setDraft(personaDraftFromRecord(initial));
  }, [isNew, personas, selectedId, settings?.activePersonaId]);

  // Drop a selection whose record disappeared in another window.
  React.useEffect(() => {
    if (!selectedId || personas.some((persona) => persona.id === selectedId)) {
      return;
    }
    setSelectedId(null);
    setIsNew(false);
    setDraft(EMPTY_PERSONA_DRAFT);
  }, [personas, selectedId]);

  // Prune batch selection when records disappear or only one persona remains.
  React.useEffect(() => {
    const validIds = new Set(personas.map((persona) => persona.id));
    setCheckedIds((current) => {
      if (current.size === 0) {
        return current;
      }
      let changed = false;
      const next = new Set<string>();
      for (const id of current) {
        if (validIds.has(id)) {
          next.add(id);
        } else {
          changed = true;
        }
      }
      return changed ? next : current;
    });
    if (personas.length <= 1 && selectionMode) {
      setSelectionMode(false);
      setCheckedIds(new Set());
    }
  }, [personas, selectionMode]);

  const filteredPersonas = React.useMemo(
    () => filterPersonas(personas, search),
    [personas, search],
  );

  const batchSummary = React.useMemo(
    () => summarizePersonaBatchDelete(personas, filteredPersonas, checkedIds, settings),
    [checkedIds, filteredPersonas, personas, settings],
  );
  const allVisibleSelected = filteredPersonas.length > 0
    && batchSummary.targetIds.length === filteredPersonas.length;
  const someVisibleSelected = batchSummary.targetIds.length > 0 && !allVisibleSelected;
  const canEnterSelection = personas.length > 1;

  const activeMode = settings?.defaultMode ?? 'replace';

  const confirmDiscard = (onConfirm: () => void) => {
    if (!dirty) {
      onConfirm();
      return;
    }
    modal.confirm({
      title: t('plugins.personas.editor.discardTitle'),
      content: t('plugins.personas.editor.discardContent'),
      okText: t('plugins.personas.editor.discardConfirm'),
      cancelText: t('common.cancel'),
      onOk: onConfirm,
    });
  };

  const handleSelectPersona = (record: PersonaRecord) => {
    if (editorOpen && !isNew && record.id === selectedId) {
      return;
    }
    confirmDiscard(() => {
      setIsNew(false);
      setSelectedId(record.id);
      setDraft(personaDraftFromRecord(record));
      resetFrontmatterHint();
      setFormError(null);
      setEditorOpen(true);
    });
  };

  /**
   * Switch the active persona from the top Select.
   *
   * When the editor has no unsaved changes, the right-hand draft follows the
   * new active persona so the page never shows one persona as active while
   * editing another. With unsaved edits the draft is kept (and the dirty badge
   * still explains why).
   */
  const handleActiveSelectChange = (personaId: string) => {
    const persona = personas.find((item) => item.id === personaId);
    if (!persona) {
      return;
    }
    if (!dirty && !isNew) {
      setSelectedId(persona.id);
      setDraft(personaDraftFromRecord(persona));
      resetFrontmatterHint();
      setFormError(null);
    }
    void handleSetActive(persona);
  };

  const handleCreate = () => {
    confirmDiscard(() => {
      setSelectionMode(false);
      setCheckedIds(new Set());
      setIsNew(true);
      setSelectedId(null);
      setDraft(EMPTY_PERSONA_DRAFT);
      resetFrontmatterHint();
      setFormError(null);
      setEditorOpen(true);
    });
  };

  const handleToggleSelectionMode = () => {
    if (batchDeleting) {
      return;
    }
    if (selectionMode) {
      setSelectionMode(false);
      setCheckedIds(new Set());
      return;
    }
    if (!canEnterSelection || saving || deleting) {
      return;
    }
    const enter = () => {
      setEditorOpen(false);
      setIsNew(false);
      setFormError(null);
      setSelectionMode(true);
      setCheckedIds(new Set());
    };
    if (editorOpen) {
      confirmDiscard(enter);
    } else {
      enter();
    }
  };

  const handleToggleBatchCheck = (personaId: string) => {
    if (batchDeleting) {
      return;
    }
    setCheckedIds((current) => {
      const next = new Set(current);
      if (next.has(personaId)) {
        next.delete(personaId);
      } else {
        next.add(personaId);
      }
      return next;
    });
  };

  const handleToggleSelectAll = (checked: boolean) => {
    if (batchDeleting) {
      return;
    }
    setCheckedIds((current) => {
      const next = new Set(current);
      for (const persona of filteredPersonas) {
        if (checked) {
          next.add(persona.id);
        } else {
          next.delete(persona.id);
        }
      }
      return next;
    });
  };

  const handleBatchDelete = () => {
    if (batchDeleting || !batchSummary.canDelete) {
      return;
    }
    const { targetIds, targets, overrideReferrers, includesActive } = batchSummary;
    const targetIdSet = new Set(targetIds);
    const previewLimit = 5;
    const previewNames = targets
      .slice(0, previewLimit)
      .map((item) => item.name)
      .join(', ');
    const syncsPromptsOnDelete = includesActive
      && Boolean(settings?.enabled)
      && (settings?.applyTarget ?? 'gateway_only') === 'gateway_and_prompts'
      && (settings?.syncPromptClis ?? []).length > 0;

    modal.confirm({
      title: t('plugins.personas.batch.deleteConfirmTitle'),
      content: (
        <div className={styles.confirmContent}>
          <p className={styles.confirmLine}>
            {t('plugins.personas.batch.deleteConfirmContent', {
              count: targetIds.length,
            })}
          </p>
          <p className={styles.confirmLine}>
            {targets.length > previewLimit
              ? t('plugins.personas.batch.deleteConfirmNamesMore', {
                names: previewNames,
                count: targets.length,
              })
              : t('plugins.personas.batch.deleteConfirmNames', {
                names: previewNames,
              })}
          </p>
          {overrideReferrers.length > 0 ? (
            <p className={styles.confirmLine}>
              {t('plugins.personas.batch.deleteConfirmReferrers', {
                tools: overrideReferrers.join(', '),
              })}
            </p>
          ) : null}
          {includesActive ? (
            <p className={styles.confirmLine}>
              {t('plugins.personas.batch.deleteConfirmActive')}
              {' '}
              {syncsPromptsOnDelete
                ? t('plugins.personas.editor.deleteConfirmActivePromptSync')
                : null}
            </p>
          ) : null}
        </div>
      ),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        localWriteSeqRef.current += 1;
        setBatchDeleting(true);
        try {
          const deletedCount = await deletePersonasBatch(targetIds);
          const [listResult, settingsResult] = await Promise.allSettled([
            listPersonas(),
            getPersonaSettings(),
          ]);
          if (listResult.status === 'fulfilled') {
            setPersonas(listResult.value);
          }
          if (settingsResult.status === 'fulfilled') {
            setSettings(settingsResult.value);
          }
          if (selectedId && targetIdSet.has(selectedId)) {
            setSelectedId(null);
            setIsNew(false);
            setDraft(EMPTY_PERSONA_DRAFT);
            resetFrontmatterHint();
            setEditorOpen(false);
          }
          setSelectionMode(false);
          setCheckedIds(new Set());
          message.success(
            t('plugins.personas.batch.deleteSuccess', {
              count: deletedCount || targetIds.length,
            }),
          );
        } catch (error) {
          message.error(
            t('plugins.personas.batch.deleteFailed', { error: formatPluginError(error) }),
          );
        } finally {
          setBatchDeleting(false);
        }
      },
    });
  };

  const handleEditorClose = () => {
    if (saving || deleting) {
      return;
    }
    confirmDiscard(() => {
      setEditorOpen(false);
      setIsNew(false);
      setSelectedId(null);
      setDraft(EMPTY_PERSONA_DRAFT);
      resetFrontmatterHint();
      setFormError(null);
    });
  };

  const handleSetActive = async (persona: PersonaRecord) => {
    if (!settings || busySettingKey || settings.activePersonaId === persona.id) {
      return;
    }
    const previous = settings;
    localWriteSeqRef.current += 1;
    setBusySettingKey('active');
    setSettings({ ...settings, activePersonaId: persona.id });
    try {
      // Partial patch: sending the whole snapshot can overwrite a concurrent
      // tray/other-window change with stale values.
      const saved = await savePersonaSettings({ activePersonaId: persona.id });
      setSettings(mergePersonaApplySettings(saved, previous));
      if (!saved.enabled) {
        message.info(t('plugins.personas.activationBar.activeWhileDisabled'));
      } else {
        message.success(
          t('plugins.personas.activationBar.setActiveSuccess', { name: persona.name }),
        );
      }
    } catch (error) {
      setSettings(previous);
      message.error(
        t('plugins.personas.activationBar.setActiveFailed', {
          error: formatPluginError(error),
        }),
      );
    } finally {
      setBusySettingKey(null);
    }
  };

  const handleToggleEnabled = async (enabled: boolean) => {
    if (!settings || busySettingKey) {
      return;
    }
    const previous = settings;
    localWriteSeqRef.current += 1;
    setBusySettingKey('enabled');
    setSettings({ ...settings, enabled });
    try {
      const saved = await savePersonaSettings({ enabled });
      setSettings(mergePersonaApplySettings(saved, previous));
      message.success(
        enabled
          ? t('plugins.personas.enable.on')
          : t('plugins.personas.enable.off'),
      );
    } catch (error) {
      setSettings(previous);
      message.error(
        t('plugins.personas.enable.toggleFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setBusySettingKey(null);
    }
  };

  const handleToggleTray = async (showInTray: boolean) => {
    if (!settings || busySettingKey) {
      return;
    }
    const previous = settings;
    localWriteSeqRef.current += 1;
    setBusySettingKey('tray');
    setSettings({ ...settings, showInTray });
    try {
      const saved = await savePersonaSettings({ showInTray });
      setSettings(mergePersonaApplySettings(saved, previous));
    } catch (error) {
      setSettings(previous);
      message.error(
        t('plugins.personas.tray.toggleFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setBusySettingKey(null);
    }
  };

  const handleModeChange = async (mode: PersonaMode) => {
    if (!settings || busySettingKey || settings.defaultMode === mode) {
      return;
    }
    const previous = settings;
    localWriteSeqRef.current += 1;
    setBusySettingKey('mode');
    setSettings({ ...settings, defaultMode: mode });
    try {
      const saved = await savePersonaSettings({ defaultMode: mode });
      setSettings(mergePersonaApplySettings(saved, previous));
    } catch (error) {
      setSettings(previous);
      message.error(
        t('plugins.personas.activationBar.modeChangeFailed', {
          error: formatPluginError(error),
        }),
      );
    } finally {
      setBusySettingKey(null);
    }
  };

  const handleApplyTargetChange = async (nextTarget: PersonaApplyTarget) => {
    if (!settings || busySettingKey) {
      return;
    }
    const currentTarget = settings.applyTarget ?? 'gateway_only';
    if (currentTarget === nextTarget) {
      return;
    }
    const previous = settings;
    localWriteSeqRef.current += 1;
    setBusySettingKey('applyTarget');
    setSettings({ ...settings, applyTarget: nextTarget });
    // No prompt-sync targets yet: open the rules drawer so the warning is
    // actionable instead of a dead end.
    if (
      nextTarget === 'gateway_and_prompts'
      && countPersonaPromptSyncTargets(settings) === 0
    ) {
      setScopeOpen(true);
    }
    try {
      const saved = await savePersonaSettings({ applyTarget: nextTarget });
      setSettings(mergePersonaApplySettings(saved, { ...previous, applyTarget: nextTarget }));
    } catch (error) {
      setSettings(previous);
      message.error(
        t('plugins.personas.applyTarget.changeFailed', {
          error: formatPluginError(error),
        }),
      );
    } finally {
      setBusySettingKey(null);
    }
  };

  const validateDraft = (): string | null => {
    const normalizedId = draft.id.trim().toLowerCase();
    if (!normalizedId || !isValidPersonaId(draft.id)) {
      return t('plugins.personas.editor.idInvalid');
    }
    // A new persona must not silently replace an existing one; edits keep
    // their own id, so the check only applies while creating.
    if (
      isNew
      && personas.some((persona) => persona.id.toLowerCase() === normalizedId)
    ) {
      return t('plugins.personas.editor.idExists');
    }
    if (!draft.name.trim()) {
      return t('plugins.personas.editor.nameRequired');
    }
    if (!draft.body.trim()) {
      return t('plugins.personas.editor.bodyRequired');
    }
    return null;
  };

  const saveDraft = async (activate: boolean) => {
    if (saving || deleting) {
      return;
    }
    const validationError = validateDraft();
    if (validationError) {
      setFormError(validationError);
      message.warning(validationError);
      return;
    }
    localWriteSeqRef.current += 1;
    setSaving(true);
    setFormError(null);
    let saved: PersonaRecord;
    try {
      saved = await upsertPersona({
        id: draft.id.trim(),
        name: draft.name.trim(),
        description: draft.description.trim(),
        body: draft.body,
        source: draft.source,
        sortOrder: draft.sortOrder,
        harness: parseGlobListInput(draft.harnessText),
        model: parseGlobListInput(draft.modelText),
        extraMeta: draft.extraMeta,
        createdAt: draft.createdAt,
        updatedAt: draft.updatedAt,
      }, !isNew);
    } catch (error) {
      message.error(
        t('plugins.personas.editor.saveFailed', { error: formatPluginError(error) }),
      );
      setSaving(false);
      return;
    }

    setIsNew(false);
    setSelectedId(saved.id);
    setDraft(personaDraftFromRecord(saved));
    resetFrontmatterHint();
    setEditorOpen(false);
    const listResult = await listPersonas().catch(() => null);
    if (listResult) {
      setPersonas(listResult);
    }
    setSaving(false);
    message.success(t('plugins.personas.editor.saveSuccess'));

    if (activate && settings) {
      localWriteSeqRef.current += 1;
      try {
        const next = await savePersonaSettings({ activePersonaId: saved.id });
        setSettings(mergePersonaApplySettings(next, settings));
        if (!next.enabled) {
          message.info(t('plugins.personas.activationBar.activeWhileDisabled'));
        } else {
          message.success(
            t('plugins.personas.activationBar.setActiveSuccess', { name: saved.name }),
          );
        }
      } catch (error) {
        message.error(
          t('plugins.personas.activationBar.setActiveFailed', {
            error: formatPluginError(error),
          }),
        );
      }
    }
  };

  const handleDelete = () => {
    if (!selectedRecord || deleting) {
      return;
    }
    if (personas.length <= 1) {
      message.warning(t('plugins.personas.editor.deleteLastGuard'));
      return;
    }
    const referrers = settings
      ? findPersonaOverrideReferrers(settings, selectedRecord.id)
      : [];
    const isActivePersona = settings?.activePersonaId === selectedRecord.id;
    const syncsPromptsOnDelete = isActivePersona
      && Boolean(settings?.enabled)
      && (settings?.applyTarget ?? 'gateway_only') === 'gateway_and_prompts'
      && (settings?.syncPromptClis ?? []).length > 0;
    modal.confirm({
      title: t('plugins.personas.editor.deleteConfirmTitle'),
      content: (
        <div className={styles.confirmContent}>
          <p className={styles.confirmLine}>
            {t('plugins.personas.editor.deleteConfirmContent', {
              name: selectedRecord.name,
            })}
          </p>
          {referrers.length > 0 ? (
            <p className={styles.confirmLine}>
              {t('plugins.personas.editor.deleteConfirmReferrers', {
                tools: referrers.join(', '),
              })}
            </p>
          ) : null}
          {isActivePersona ? (
            <p className={styles.confirmLine}>
              {t('plugins.personas.editor.deleteConfirmActive')}
              {' '}
              {syncsPromptsOnDelete
                ? t('plugins.personas.editor.deleteConfirmActivePromptSync')
                : null}
            </p>
          ) : null}
        </div>
      ),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        localWriteSeqRef.current += 1;
        setDeleting(true);
        try {
          await deletePersona(selectedRecord.id);
          const [listResult, settingsResult] = await Promise.allSettled([
            listPersonas(),
            getPersonaSettings(),
          ]);
          if (listResult.status === 'fulfilled') {
            setPersonas(listResult.value);
          }
          if (settingsResult.status === 'fulfilled') {
            setSettings(settingsResult.value);
          }
          setSelectedId(null);
          setIsNew(false);
          setDraft(EMPTY_PERSONA_DRAFT);
          resetFrontmatterHint();
          setEditorOpen(false);
          message.success(t('plugins.personas.editor.deleteSuccess'));
        } catch (error) {
          message.error(
            t('plugins.personas.editor.deleteFailed', { error: formatPluginError(error) }),
          );
        } finally {
          setDeleting(false);
        }
      },
    });
  };

  const handleBodyChange = (nextValue: string) => {
    setDraft((current) => ({ ...current, body: nextValue }));
    // Same affordance the old paste handler had, now also covering
    // frontmatter typed or pasted into the editor.
    if (!frontmatterIgnored && nextValue.trimStart().startsWith('---')) {
      const parsed = parsePersonaFrontmatter(nextValue);
      if (parsed.hasFrontmatter) {
        setFrontmatterHint((current) => current ?? parsed);
      }
    }
  };

  const applyFrontmatter = () => {
    if (!frontmatterHint) {
      return;
    }
    setDraft((current) => ({
      ...current,
      id: isNew && frontmatterHint.id ? frontmatterHint.id : current.id,
      name: frontmatterHint.name || current.name,
      description: frontmatterHint.description || current.description,
      sortOrder: frontmatterHint.order ?? current.sortOrder,
      harnessText: frontmatterHint.harness.length > 0
        ? formatGlobListInput(frontmatterHint.harness)
        : current.harnessText,
      modelText: frontmatterHint.model.length > 0
        ? formatGlobListInput(frontmatterHint.model)
        : current.modelText,
      body: frontmatterHint.body,
    }));
    // Surface the extracted matching rules so they are not applied invisibly.
    if (
      frontmatterHint.order !== null
      || frontmatterHint.harness.length > 0
      || frontmatterHint.model.length > 0
    ) {
      setAdvancedOpen(true);
    }
    resetFrontmatterHint();
    message.success(t('plugins.personas.editor.frontmatterApplied'));
  };

  const handlePreview = () => {
    if (!draft.body.trim()) {
      message.warning(t('plugins.personas.editor.bodyRequired'));
      return;
    }
    setPreviewOpen(true);
  };

  const handlePush = () => {
    if (!selectedRecord || isNew || dirty) {
      message.warning(t('plugins.personas.editor.saveFirst'));
      return;
    }
    setPushOpen(true);
  };

  const scopeSummary = settings
    ? formatPersonaScopeSummary(settings, t)
    : t('plugins.personas.scope.summaryAll');
  const activeApplyTarget: PersonaApplyTarget = settings?.applyTarget ?? 'gateway_only';
  const promptSyncCount = settings ? countPersonaPromptSyncTargets(settings) : 0;
  const applyTargetHint = !settings?.enabled
    ? t('plugins.personas.activationBar.disabledHint')
    : activeApplyTarget === 'gateway_and_prompts'
      ? (promptSyncCount > 0
        ? t('plugins.personas.applyTarget.gatewayAndPromptsHint', { count: promptSyncCount })
        : t('plugins.personas.applyTarget.gatewayAndPromptsNoTargets'))
      : t('plugins.personas.applyTarget.gatewayOnlyHint');

  return (
    <div className={styles.view}>
      <div className={styles.pageHeader}>
        <div className={styles.pageHeading}>
          <h2 className={styles.pageTitle}>{t('plugins.personas.title')}</h2>
          <p className={styles.pageSubtitle}>{t('plugins.personas.subtitle')}</p>
        </div>
        <div className={styles.headerActions}>
          <div className={styles.headerSwitch}>
            <span className={styles.switchLabel}>{t('plugins.personas.enable.label')}</span>
            <Switch
              size="small"
              checked={Boolean(settings?.enabled)}
              loading={busySettingKey === 'enabled'}
              disabled={!settings || Boolean(busySettingKey)}
              aria-label={t('plugins.personas.enable.label')}
              onChange={(checked) => void handleToggleEnabled(checked)}
            />
          </div>
          {supportsTray && (
          <div className={styles.headerSwitch}>
            <span className={styles.switchLabel}>{t('plugins.personas.tray.label')}</span>
            <Tooltip
              title={settings && !settings.enabled
                ? t('plugins.personas.tray.disabledTooltip')
                : t('plugins.personas.tray.tooltip')}
            >
              <span className={styles.switchWrap}>
                <Switch
                  size="small"
                  checked={Boolean(settings?.enabled && (settings?.showInTray ?? true))}
                  loading={busySettingKey === 'tray'}
                  disabled={!settings || !settings.enabled || Boolean(busySettingKey)}
                  aria-label={t('plugins.personas.tray.label')}
                  onChange={(checked) => void handleToggleTray(checked)}
                />
              </span>
            </Tooltip>
          </div>
          )}
          <button
            type="button"
            className={styles.actionButton}
            onClick={() => setImportOpen(true)}
          >
            <Upload size={15} aria-hidden="true" />
            <span>{t('plugins.personas.actions.import')}</span>
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={handleCreate}
          >
            <Plus size={15} aria-hidden="true" />
            <span>{t('plugins.personas.actions.create')}</span>
          </button>
          <Tooltip title={t('common.refresh')}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('common.refresh')}
              disabled={refreshing}
              onClick={() => void loadAll('manual')}
            >
              <RefreshCw
                size={15}
                className={refreshing ? styles.spin : undefined}
                aria-hidden="true"
              />
            </button>
          </Tooltip>
        </div>
      </div>

      <div className={styles.activationBar}>
        <div className={styles.activationField}>
          <span className={styles.activationLabel}>
            {settings?.enabled
              ? t('plugins.personas.activationBar.activeLabel')
              : t('plugins.personas.activationBar.selectedLabel')}
          </span>
          <Select
            className={styles.activeSelect}
            value={settings?.activePersonaId ?? undefined}
            placeholder={t('plugins.personas.activationBar.selectPlaceholder')}
            disabled={!settings || Boolean(busySettingKey)}
            loading={busySettingKey === 'active'}
            options={personas.map((persona) => ({
              value: persona.id,
              label: persona.name,
            }))}
            onChange={handleActiveSelectChange}
          />
        </div>
        <div className={styles.activationField}>
          <span className={styles.activationLabel}>
            {t('plugins.personas.applyTarget.label')}
          </span>
          <div
            className={styles.segmented}
            role="group"
            aria-label={t('plugins.personas.applyTarget.label')}
          >
            {PERSONA_APPLY_TARGETS.map((target) => (
              <button
                key={target}
                type="button"
                className={`${styles.segmentButton} ${
                  activeApplyTarget === target ? styles.segmentButtonActive : ''
                }`}
                aria-pressed={activeApplyTarget === target}
                disabled={!settings || Boolean(busySettingKey)}
                onClick={() => void handleApplyTargetChange(target)}
              >
                {personaApplyTargetLabel(target, t)}
              </button>
            ))}
          </div>
        </div>
        <div className={styles.activationField}>
          <span className={styles.activationLabel}>
            {t('plugins.personas.activationBar.modeLabel')}
          </span>
          <div
            className={styles.segmented}
            role="group"
            aria-label={t('plugins.personas.activationBar.modeLabel')}
          >
            {PERSONA_MODES.map((mode) => (
              <button
                key={mode}
                type="button"
                className={`${styles.segmentButton} ${
                  activeMode === mode ? styles.segmentButtonActive : ''
                }`}
                aria-pressed={activeMode === mode}
                disabled={!settings || Boolean(busySettingKey)}
                onClick={() => void handleModeChange(mode)}
              >
                {personaModeLabel(mode, t)}
              </button>
            ))}
          </div>
        </div>
        <button
          type="button"
          className={styles.scopePill}
          disabled={!settings}
          onClick={() => setScopeOpen(true)}
        >
          <SlidersHorizontal size={13} aria-hidden="true" />
          <span>{scopeSummary}</span>
        </button>
      </div>
      <p className={styles.modeHint}>
        <span>{applyTargetHint}</span>
        {settings?.enabled ? <span>{personaModeDescription(activeMode, t)}</span> : null}
      </p>

      {loadError ? (
        <div className={styles.noticeError} role="alert">
          <CircleAlert size={15} aria-hidden="true" />
          <span className={styles.noticeText}>
            {t('plugins.personas.editor.loadFailed', { error: loadError })}
          </span>
          <button
            type="button"
            className={styles.textButton}
            onClick={() => void loadAll('initial')}
          >
            {t('common.retry')}
          </button>
        </div>
      ) : null}

      {loading && personas.length === 0 ? (
        <div className={styles.loading}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      ) : (
        <div className={styles.workspace}>
          <div className={styles.listPanel}>
            <div className={styles.listToolbar}>
              <Input
                allowClear
                value={searchInput}
                onChange={(event) => setSearchInput(event.target.value)}
                prefix={<Search size={14} aria-hidden="true" />}
                placeholder={t('plugins.personas.list.searchPlaceholder')}
                aria-label={t('plugins.personas.list.searchPlaceholder')}
                className={styles.searchInput}
              />
              <Tooltip
                title={!selectionMode && !canEnterSelection
                  ? t('plugins.personas.batch.disabledTooltip')
                  : undefined}
              >
                <span className={styles.tooltipHost}>
                  <button
                    type="button"
                    className={`${styles.actionButton} ${
                      selectionMode ? styles.actionButtonActive : ''
                    }`}
                    aria-pressed={selectionMode}
                    disabled={batchDeleting || (!selectionMode && !canEnterSelection)}
                    onClick={handleToggleSelectionMode}
                  >
                    <CheckSquare size={14} aria-hidden="true" />
                    <span>
                      {selectionMode
                        ? t('plugins.personas.batch.exit')
                        : t('plugins.personas.batch.enter')}
                    </span>
                  </button>
                </span>
              </Tooltip>
            </div>
            {selectionMode ? (
              <div
                className={styles.batchBar}
                role="region"
                aria-label={t('plugins.personas.batch.barLabel')}
              >
                <Checkbox
                  checked={allVisibleSelected}
                  indeterminate={someVisibleSelected}
                  disabled={filteredPersonas.length === 0 || batchDeleting}
                  className={styles.batchSelectAll}
                  onChange={(event) => handleToggleSelectAll(event.target.checked)}
                >
                  {t('plugins.personas.batch.selectAll')}
                </Checkbox>
                <span className={styles.batchDivider} aria-hidden="true" />
                <span className={styles.batchCount}>
                  {t('plugins.personas.batch.selected', {
                    count: batchSummary.targetIds.length,
                  })}
                </span>
                <div className={styles.batchActions}>
                  <Tooltip
                    title={batchSummary.violatesLastGuard
                      ? t('plugins.personas.batch.deleteDisabledKeepOne')
                      : batchSummary.targetIds.length === 0
                        ? t('plugins.personas.batch.deleteDisabledEmpty')
                        : undefined}
                  >
                    <span className={styles.tooltipHost}>
                      <button
                        type="button"
                        className={`${styles.batchButton} ${styles.batchButtonDanger}`}
                        disabled={batchDeleting || !batchSummary.canDelete}
                        onClick={handleBatchDelete}
                      >
                        <Trash2 size={13} aria-hidden="true" />
                        <span>
                          {batchSummary.targetIds.length > 0
                            ? t('plugins.personas.batch.deleteSelectedCount', {
                              count: batchSummary.targetIds.length,
                            })
                            : t('plugins.personas.batch.delete')}
                        </span>
                      </button>
                    </span>
                  </Tooltip>
                  <button
                    type="button"
                    className={styles.batchClear}
                    disabled={batchDeleting}
                    onClick={handleToggleSelectionMode}
                  >
                    <X size={13} aria-hidden="true" />
                    <span>{t('plugins.personas.batch.cancel')}</span>
                  </button>
                </div>
              </div>
            ) : null}
            <div
              className={styles.listScroll}
              role="list"
              aria-label={t('plugins.personas.title')}
            >
              {filteredPersonas.length === 0 ? (
                <div className={styles.listEmpty}>
                  {personas.length === 0
                    ? t('plugins.personas.list.empty')
                    : t('plugins.personas.list.filteredEmpty')}
                </div>
              ) : filteredPersonas.map((persona) => {
                const isActivePersona = settings?.activePersonaId === persona.id;
                const isSelected = !isNew && selectedId === persona.id;
                const isBatchChecked = selectionMode && checkedIds.has(persona.id);
                const itemClassName = selectionMode
                  ? `${styles.personaItem} ${isBatchChecked ? styles.personaItemChecked : ''}`
                  : `${styles.personaItem} ${
                    isSelected ? styles.personaItemSelected : ''
                  } ${isActivePersona ? styles.personaItemActive : ''}`;
                return (
                  <div
                    key={persona.id}
                    role="listitem"
                    className={itemClassName}
                  >
                    <button
                      type="button"
                      className={styles.personaSelect}
                      aria-label={selectionMode
                        ? t('plugins.personas.batch.selectCard', { name: persona.name })
                        : persona.name}
                      aria-pressed={selectionMode ? isBatchChecked : isSelected}
                      disabled={batchDeleting}
                      onClick={() => {
                        if (selectionMode) {
                          handleToggleBatchCheck(persona.id);
                        } else {
                          handleSelectPersona(persona);
                        }
                      }}
                    >
                      <span
                        className={`${styles.personaTitleRow} ${
                          !selectionMode && !isActivePersona
                            ? styles.personaTitleRowWithAction
                            : ''
                        }`}
                      >
                        {selectionMode ? (
                          <span
                            className={`${styles.checkBox} ${
                              isBatchChecked ? styles.checkBoxChecked : ''
                            }`}
                            aria-hidden="true"
                          >
                            {isBatchChecked ? <Check size={11} strokeWidth={2.5} /> : null}
                          </span>
                        ) : null}
                        <span className={styles.personaName}>{persona.name}</span>
                        {isActivePersona ? (
                          <span
                            className={`${styles.activeTag} ${
                              settings?.enabled ? '' : styles.activeTagIdle
                            }`}
                          >
                            {settings?.enabled
                              ? t('plugins.personas.list.activeTag')
                              : t('plugins.personas.list.selectedTag')}
                          </span>
                        ) : null}
                      </span>
                      <code className={styles.personaId}>{persona.id}</code>
                      {persona.description ? (
                        <span className={styles.personaDesc}>{persona.description}</span>
                      ) : null}
                      <span className={styles.personaMeta}>
                        {t('plugins.personas.list.charCount', {
                          count: persona.body.length,
                        })}
                      </span>
                    </button>
                    {selectionMode || isActivePersona ? null : (
                      <button
                        type="button"
                        className={styles.setActiveButton}
                        disabled={!settings || Boolean(busySettingKey)}
                        onClick={(event) => {
                          event.stopPropagation();
                          void handleSetActive(persona);
                        }}
                      >
                        <Check size={12} aria-hidden="true" />
                        <span>{t('plugins.personas.list.setActive')}</span>
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
          </div>

          <PersonaEditorDrawer
            open={editorOpen}
            isNew={isNew}
            dirty={dirty}
            draft={draft}
            saving={saving}
            deleting={deleting}
            personaCount={personas.length}
            selectedRecord={selectedRecord}
            selectedId={selectedId}
            advancedOpen={advancedOpen}
            frontmatterHint={frontmatterHint}
            formError={formError}
            onClose={handleEditorClose}
            onDelete={handleDelete}
            onPush={handlePush}
            onPreview={handlePreview}
            onSave={(activate) => void saveDraft(activate)}
            onDraftChange={setDraft}
            onAdvancedOpenChange={setAdvancedOpen}
            onBodyChange={handleBodyChange}
            onApplyFrontmatter={applyFrontmatter}
            onIgnoreFrontmatter={() => {
              setFrontmatterHint(null);
              setFrontmatterIgnored(true);
            }}
          />
        </div>
      )}

      <PersonaScopeDrawer
        open={scopeOpen}
        settings={settings}
        personas={personas}
        onClose={() => setScopeOpen(false)}
        onSaved={(next) => {
          localWriteSeqRef.current += 1;
          setSettings(next);
          setScopeOpen(false);
        }}
      />
      <ImportPersonaModal
        open={importOpen}
        settings={settings}
        onClose={() => setImportOpen(false)}
        onImported={() => {
          void listPersonas().then(setPersonas).catch(() => undefined);
        }}
      />
      <PersonaPushToCliModal
        open={pushOpen}
        personaId={selectedRecord?.id ?? null}
        personaName={selectedRecord?.name ?? ''}
        personaBodyLength={selectedRecord?.body.length ?? 0}
        onClose={() => setPushOpen(false)}
      />
      <PersonaPreviewModal
        open={previewOpen}
        personaName={draft.name || draft.id}
        body={draft.body}
        defaultMode={activeMode}
        defaultAppendPosition={settings?.appendPosition ?? 'prepend'}
        onClose={() => setPreviewOpen(false)}
      />
    </div>
  );
};

export default PluginPersonasView;
