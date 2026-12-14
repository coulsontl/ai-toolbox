import React from 'react';
import { App, Checkbox, Drawer, Radio, Select, Spin, Switch } from 'antd';
import { Save, TriangleAlert } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useRuntimeStore } from '@/stores/runtimeStore';
import {
  listPersonaGatewayTargets,
  listPersonaPromptTargets,
  savePersonaSettings,
  type PersonaApplyTarget,
  type PersonaAppendPosition,
  type PersonaGatewayTarget,
  type PersonaPromptTarget,
  type PersonaRecord,
  type PersonaScopeMode,
  type PersonaSettings,
  type PersonaTargetOverride,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  findStalePersonaTargetKeys,
  personaAppendPositionLabel,
  personaModeLabel,
  personaPromptLayerLabel,
  personaScopeModeLabel,
} from '../utils/personaHelpers';
import styles from './PersonaModals.module.less';

interface PersonaScopeDrawerProps {
  open: boolean;
  settings: PersonaSettings | null;
  personas: PersonaRecord[];
  onClose: () => void;
  onSaved: (settings: PersonaSettings) => void;
}

const PERSONA_MODES = ['replace', 'strict', 'append', 'off'] as const;

const PersonaScopeDrawer: React.FC<PersonaScopeDrawerProps> = ({
  open,
  settings,
  personas,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const [scopeMode, setScopeMode] = React.useState<PersonaScopeMode>('all');
  const [scopeTargets, setScopeTargets] = React.useState<string[]>([]);
  const [appendPosition, setAppendPosition] = React.useState<PersonaAppendPosition>('prepend');
  const [skipSubagents, setSkipSubagents] = React.useState(false);
  const [showInTray, setShowInTray] = React.useState(true);
  const supportsTray = useRuntimeStore((state) => state.capabilities.supportsTray);
  const [overrides, setOverrides] = React.useState<Record<string, PersonaTargetOverride>>({});
  const [applyTarget, setApplyTarget] = React.useState<PersonaApplyTarget>('gateway_only');
  const [syncPromptClis, setSyncPromptClis] = React.useState<string[]>([]);
  const [promptTargets, setPromptTargets] = React.useState<PersonaPromptTarget[]>([]);
  const [promptTargetsLoading, setPromptTargetsLoading] = React.useState(false);
  const [promptTargetsError, setPromptTargetsError] = React.useState<string | null>(null);
  const [targets, setTargets] = React.useState<PersonaGatewayTarget[]>([]);
  const [targetsLoading, setTargetsLoading] = React.useState(false);
  const [targetsError, setTargetsError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  const initializedRef = React.useRef(false);

  const loadTargets = React.useCallback(async () => {
    setTargetsLoading(true);
    setTargetsError(null);
    try {
      setTargets(await listPersonaGatewayTargets());
    } catch (error) {
      setTargetsError(formatPluginError(error));
    } finally {
      setTargetsLoading(false);
    }
  }, []);

  const loadPromptTargets = React.useCallback(async () => {
    setPromptTargetsLoading(true);
    setPromptTargetsError(null);
    try {
      setPromptTargets(await listPersonaPromptTargets());
    } catch (error) {
      setPromptTargetsError(formatPluginError(error));
    } finally {
      setPromptTargetsLoading(false);
    }
  }, []);

  React.useEffect(() => {
    if (!open) {
      initializedRef.current = false;
      return;
    }
    if (initializedRef.current) {
      return;
    }
    initializedRef.current = true;
    setFormError(null);
    setSaving(false);
    if (settings) {
      setScopeMode(settings.scopeMode);
      setScopeTargets([...settings.scopeTargets]);
      setAppendPosition(settings.appendPosition);
      setSkipSubagents(settings.skipSubagents);
      setShowInTray(settings.showInTray);
      setOverrides({ ...settings.overrides });
      setApplyTarget(settings.applyTarget ?? 'gateway_only');
      setSyncPromptClis([...(settings.syncPromptClis ?? [])]);
    }
    void loadTargets();
    void loadPromptTargets();
  }, [loadPromptTargets, loadTargets, open, settings]);

  const activePersonaName = personas.find(
    (persona) => persona.id === settings?.activePersonaId,
  )?.name ?? '';

  const globalModeLabel = personaModeLabel(settings?.defaultMode ?? 'replace', t);
  const followPersonaLabel = activePersonaName
    ? t('plugins.personas.scope.followGlobalPersona', { name: activePersonaName })
    : t('plugins.personas.scope.followGlobal');
  const followModeLabel = t('plugins.personas.scope.followGlobalMode', {
    name: globalModeLabel,
  });

  // Historical settings can keep keys for tools that were removed or are not
  // visible right now. Only trust the list once it loaded without an error.
  const staleKeys = React.useMemo(() => {
    if (targetsLoading || targetsError || targets.length === 0) {
      return [];
    }
    return findStalePersonaTargetKeys(
      { scopeTargets, overrides },
      targets.map((target) => target.key),
    );
  }, [overrides, scopeTargets, targets, targetsError, targetsLoading]);

  const toggleScopeTarget = (key: string, checked: boolean) => {
    setScopeTargets((current) => {
      if (checked) {
        return current.includes(key) ? current : [...current, key];
      }
      return current.filter((item) => item !== key);
    });
  };

  const togglePromptTarget = (key: string, checked: boolean) => {
    setSyncPromptClis((current) => {
      if (checked) {
        return current.includes(key) ? current : [...current, key];
      }
      return current.filter((item) => item !== key);
    });
  };

  const updateOverride = (key: string, patch: Partial<PersonaTargetOverride>) => {
    setOverrides((current) => {
      const entry: PersonaTargetOverride = { ...current[key], ...patch };
      const personaId = entry.personaId?.trim() ?? '';
      const mode = entry.mode?.trim() ?? '';
      const next = { ...current };
      if (!personaId && !mode) {
        delete next[key];
      } else {
        next[key] = entry;
      }
      return next;
    });
  };

  const handleCleanupStale = () => {
    if (staleKeys.length === 0) {
      return;
    }
    const stale = new Set(staleKeys);
    setScopeTargets((current) => current.filter((key) => !stale.has(key)));
    setOverrides((current) => {
      const next = { ...current };
      for (const key of stale) {
        delete next[key];
      }
      return next;
    });
    message.success(t('plugins.personas.scope.staleCleaned', {
      count: staleKeys.length,
    }));
  };

  const handleSave = async () => {
    if (!settings || saving) {
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const saved = await savePersonaSettings({
        scopeMode,
        scopeTargets,
        appendPosition,
        skipSubagents,
        showInTray,
        overrides,
        applyTarget,
        syncPromptClis,
      });
      message.success(t('plugins.personas.scope.saveSuccess'));
      // Keep the local choice if the backend reply predates those fields, so
      // the drawer's own save cannot flip "how personas apply" back.
      onSaved({
        ...saved,
        applyTarget: saved.applyTarget ?? applyTarget,
        syncPromptClis: saved.syncPromptClis ?? syncPromptClis,
      });
    } catch (error) {
      setFormError(
        t('plugins.personas.scope.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <Drawer
      open={open}
      size={820}
      title={t('plugins.personas.scope.title')}
      onClose={saving ? undefined : onClose}
      rootClassName={styles.drawerRoot}
      styles={{ body: { padding: 16 } }}
      footer={(
        <div className={styles.drawerFooter}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={saving}
            onClick={onClose}
          >
            {t('common.cancel')}
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={saving || !settings}
            onClick={() => void handleSave()}
          >
            <Save size={15} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.personas.scope.saving')
                : t('plugins.personas.scope.save')}
            </span>
          </button>
        </div>
      )}
    >
      <div className={styles.drawerContent}>
        <p className={styles.introText}>{t('plugins.personas.scope.description')}</p>

        <div className={styles.sectionCard}>
          <h3 className={styles.sectionTitle}>{t('plugins.personas.scope.globalTitle')}</h3>

          <div className={styles.fieldRow}>
            <span className={styles.fieldLabel}>
              {t('plugins.personas.scope.scopeModeLabel')}
            </span>
            <Radio.Group
              className={styles.radioGroup}
              value={scopeMode}
              onChange={(event) => setScopeMode(event.target.value as PersonaScopeMode)}
            >
              <Radio value="all">{personaScopeModeLabel('all', t)}</Radio>
              <Radio value="include">{personaScopeModeLabel('include', t)}</Radio>
              <Radio value="exclude">{personaScopeModeLabel('exclude', t)}</Radio>
            </Radio.Group>
          </div>

          <div className={styles.fieldRow}>
            <span className={styles.fieldLabel}>
              {t('plugins.personas.scope.appendPositionLabel')}
            </span>
            <div className={styles.controlStack}>
              <Select<PersonaAppendPosition>
                className={styles.wideSelect}
                value={appendPosition}
                options={(['prepend', 'append'] as PersonaAppendPosition[]).map((position) => ({
                  value: position,
                  label: personaAppendPositionLabel(position, t),
                }))}
                onChange={setAppendPosition}
              />
              <span className={styles.sectionHint}>
                {t('plugins.personas.scope.appendPositionHint')}
              </span>
            </div>
          </div>

          <div className={styles.switchRow}>
            <span className={styles.switchText}>
              <span className={styles.switchLabel}>
                {t('plugins.personas.scope.skipSubagents')}
              </span>
              <span className={styles.switchHint}>
                {t('plugins.personas.scope.skipSubagentsHint')}
              </span>
            </span>
            <Switch
              size="small"
              checked={skipSubagents}
              aria-label={t('plugins.personas.scope.skipSubagents')}
              onChange={setSkipSubagents}
            />
          </div>

          {supportsTray && (
            <div className={styles.switchRow}>
              <span className={styles.switchText}>
                <span className={styles.switchLabel}>
                  {t('plugins.personas.scope.showInTray')}
                </span>
                <span className={styles.switchHint}>
                  {t('plugins.personas.scope.showInTrayHint')}
                </span>
              </span>
              <Switch
                size="small"
                checked={showInTray}
                aria-label={t('plugins.personas.scope.showInTray')}
                onChange={setShowInTray}
              />
            </div>
          )}
        </div>

        <div className={styles.sectionCard}>
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>{t('plugins.personas.scope.applyTitle')}</h3>
            <span className={styles.sectionHint}>{t('plugins.personas.scope.applyHint')}</span>
          </div>

          <Radio.Group
            className={styles.radioGroup}
            value={applyTarget}
            onChange={(event) => setApplyTarget(event.target.value as PersonaApplyTarget)}
          >
            <Radio value="gateway_only">
              {t('plugins.personas.scope.applyGatewayOnly')}
            </Radio>
            <Radio value="gateway_and_prompts">
              {t('plugins.personas.scope.applyGatewayAndPrompts')}
            </Radio>
          </Radio.Group>

          <div className={styles.noticeWarning}>
            <TriangleAlert size={14} aria-hidden="true" />
            <span>{t('plugins.personas.scope.applySafetyNotice')}</span>
          </div>

          {applyTarget === 'gateway_and_prompts' ? (
            <>
              <span className={styles.fieldLabel}>
                {t('plugins.personas.scope.promptTargetsLabel')}
              </span>

              {promptTargetsLoading ? (
                <div className={styles.loadingRow}>
                  <Spin size="small" />
                  <span>{t('common.loading')}</span>
                </div>
              ) : null}

              {promptTargetsError ? (
                <div className={styles.inlineError}>
                  <span>
                    {t('plugins.personas.scope.promptTargetsLoadFailed', {
                      error: promptTargetsError,
                    })}
                  </span>
                  <button
                    type="button"
                    className={styles.textButton}
                    onClick={() => void loadPromptTargets()}
                  >
                    {t('plugins.personas.scope.targetsRetry')}
                  </button>
                </div>
              ) : null}

              {!promptTargetsLoading && !promptTargetsError && promptTargets.length === 0 ? (
                <span className={styles.emptyText}>
                  {t('plugins.personas.scope.promptTargetsEmpty')}
                </span>
              ) : null}

              {promptTargets.length > 0 ? (
                <div className={styles.targetGrid}>
                  {promptTargets.map((target) => {
                    const layerLabel = personaPromptLayerLabel(target.layer, t);
                    return (
                      <label key={target.key} className={styles.targetOption}>
                        <Checkbox
                          checked={syncPromptClis.includes(target.key)}
                          aria-label={target.displayName}
                          onChange={(event) => togglePromptTarget(
                            target.key,
                            event.target.checked,
                          )}
                        />
                        <span className={styles.targetBody}>
                          <span className={styles.targetTopRow}>
                            <span className={styles.targetName}>{target.displayName}</span>
                            {layerLabel ? (
                              <span className={styles.targetLayer}>{layerLabel}</span>
                            ) : null}
                          </span>
                          {target.targetFile ? (
                            <code className={styles.targetFile} title={target.targetFile}>
                              {target.targetFile}
                            </code>
                          ) : (
                            <code className={styles.targetKey}>{target.key}</code>
                          )}
                          {target.note ? (
                            <span className={styles.targetNote}>{target.note}</span>
                          ) : null}
                        </span>
                      </label>
                    );
                  })}
                </div>
              ) : null}

              <span className={styles.sectionHint}>
                {t('plugins.personas.scope.promptTargetsHint')}
              </span>
            </>
          ) : null}
        </div>

        <div className={styles.sectionCard}>
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>{t('plugins.personas.scope.targetsTitle')}</h3>
            <span className={styles.sectionHint}>{t('plugins.personas.scope.targetsHint')}</span>
          </div>

          {targetsLoading ? (
            <div className={styles.loadingRow}>
              <Spin size="small" />
              <span>{t('common.loading')}</span>
            </div>
          ) : null}

          {targetsError ? (
            <div className={styles.inlineError}>
              <span>
                {t('plugins.personas.scope.targetsLoadFailed', { error: targetsError })}
              </span>
              <button
                type="button"
                className={styles.textButton}
                onClick={() => void loadTargets()}
              >
                {t('plugins.personas.scope.targetsRetry')}
              </button>
            </div>
          ) : null}

          {!targetsLoading && !targetsError && targets.length === 0 ? (
            <span className={styles.emptyText}>{t('plugins.personas.scope.noTargets')}</span>
          ) : null}

          {targets.length > 0 ? (
            <div className={styles.tableScroller}>
              <div className={styles.tableInner}>
                <div className={styles.tableHeader}>
                  <span>{t('plugins.personas.scope.tableTool')}</span>
                  <span>{t('plugins.personas.scope.tableStatus')}</span>
                  <span>{t('plugins.personas.scope.tableScope')}</span>
                  <span>{t('plugins.personas.scope.tablePersona')}</span>
                  <span>{t('plugins.personas.scope.tableMode')}</span>
                </div>
                {targets.map((target) => {
                  const override = overrides[target.key];
                  return (
                    <div key={target.key} className={styles.tableRow}>
                      <div className={styles.tableToolCell}>
                        <span className={styles.tableToolName}>{target.displayName}</span>
                        <code className={styles.tableToolKey}>{target.key}</code>
                      </div>
                      <div className={styles.tableStatusCell}>
                        <span
                          className={
                            target.takenOver ? styles.statusTaken : styles.statusDirect
                          }
                        >
                          {target.takenOver
                            ? t('plugins.personas.scope.takenOver')
                            : t('plugins.personas.scope.notTakenOver')}
                        </span>
                      </div>
                      <div className={styles.tableCheckCell}>
                        {scopeMode === 'all' ? (
                          <span className={styles.mutedDash}>
                            {t('plugins.personas.scope.scopeAll')}
                          </span>
                        ) : (
                          <Checkbox
                            checked={scopeTargets.includes(target.key)}
                            aria-label={`${t('plugins.personas.scope.tableScope')}: ${target.displayName}`}
                            onChange={(event) => toggleScopeTarget(
                              target.key,
                              event.target.checked,
                            )}
                          />
                        )}
                      </div>
                      <div className={styles.tableSelectCell}>
                        <Select
                          className={styles.tableSelect}
                          popupMatchSelectWidth={false}
                          value={override?.personaId ?? ''}
                          options={[
                            { value: '', label: followPersonaLabel },
                            ...personas.map((persona) => ({
                              value: persona.id,
                              label: persona.name,
                            })),
                          ]}
                          aria-label={`${t('plugins.personas.scope.tablePersona')}: ${target.displayName}`}
                          onChange={(personaId: string) => updateOverride(target.key, {
                            personaId: personaId || null,
                          })}
                        />
                      </div>
                      <div className={styles.tableSelectCell}>
                        <Select
                          className={styles.tableSelect}
                          popupMatchSelectWidth={false}
                          value={override?.mode ?? ''}
                          options={[
                            { value: '', label: followModeLabel },
                            ...PERSONA_MODES.map((mode) => ({
                              value: mode,
                              label: personaModeLabel(mode, t),
                            })),
                          ]}
                          aria-label={`${t('plugins.personas.scope.tableMode')}: ${target.displayName}`}
                          onChange={(mode: string) => updateOverride(target.key, {
                            mode: (mode || null) as PersonaTargetOverride['mode'],
                          })}
                        />
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>
          ) : null}

          {staleKeys.length > 0 ? (
            <div className={styles.staleBar}>
              <TriangleAlert size={14} aria-hidden="true" />
              <span className={styles.staleText}>
                <strong>
                  {t('plugins.personas.scope.staleTitle', { count: staleKeys.length })}
                </strong>
                {' '}
                {t('plugins.personas.scope.staleDescription', {
                  tools: staleKeys.join(', '),
                })}
              </span>
              <button
                type="button"
                className={styles.textButton}
                onClick={handleCleanupStale}
              >
                {t('plugins.personas.scope.staleCleanup')}
              </button>
            </div>
          ) : null}
        </div>

        {formError ? <div className={styles.formError}>{formError}</div> : null}
      </div>
    </Drawer>
  );
};

export default PersonaScopeDrawer;
