import React from 'react';
import { App, Checkbox, Input, Modal, Select } from '@/ui';
import {
  Bell,
  CalendarClock,
  CircleAlert,
  Clock,
  CornerDownRight,
  Save,
  Search,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  upsertCheckinPlan,
  type CheckinPlan,
  type CheckinPlanInput,
  type CheckinScheduleSnapshot,
  type PluginAccountSummary,
  type PluginProviderRow,
  type PluginTaskNotifySettings,
} from '@/services';
import PluginIcon from './PluginIcon';
import {
  CHECKIN_DESKTOP_NOTIFY_CHANNEL_ID,
  DEFAULT_CHECKIN_END_TIME,
  DEFAULT_CHECKIN_START_TIME,
  buildPlanWindowPreviewGroups,
  findProviderPlanConflicts,
  formatBeijingShortTime,
  formatHhmm,
  normalizeCheckinNotifyChannelIds,
  normalizeCheckinNotifyMode,
  parseHhmm,
  resolveCheckinNotifyTargetStatus,
  resolvePlanProviderWindow,
  type CheckinNotifyModeValue,
} from '../utils/checkinHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CheckinPlanEditorModal.module.less';

interface CheckinPlanEditorModalProps {
  open: boolean;
  /** The plan being edited; `null` creates a new plan. */
  plan: CheckinPlan | null;
  /** Every existing plan, used for channel ownership conflict hints. */
  plans: readonly CheckinPlan[];
  providers: readonly PluginProviderRow[];
  accounts: readonly PluginAccountSummary[];
  snapshot: CheckinScheduleSnapshot | null;
  /** Shared task notification settings; `null` when unavailable. */
  notifySettings?: PluginTaskNotifySettings | null;
  /** Opens the shared notification channel manager above this editor. */
  onOpenNotifySettings?: () => void;
  onClose: () => void;
  onSaved: (plan: CheckinPlan) => void | Promise<void>;
}

interface ChannelCandidate {
  providerId: string;
  name: string;
  icon: string;
  loaded: boolean;
}

const CheckinPlanEditorModal: React.FC<CheckinPlanEditorModalProps> = ({
  open,
  plan,
  plans,
  providers,
  accounts,
  snapshot,
  notifySettings = null,
  onOpenNotifySettings,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const [planName, setPlanName] = React.useState('');
  const [startTime, setStartTime] = React.useState(DEFAULT_CHECKIN_START_TIME);
  const [endTime, setEndTime] = React.useState(DEFAULT_CHECKIN_END_TIME);
  const [selectedProviderIds, setSelectedProviderIds] = React.useState<Set<string>>(
    () => new Set(),
  );
  const [customStartByProvider, setCustomStartByProvider] = React.useState<
    Record<string, string>
  >({});
  const [notifyModeByProvider, setNotifyModeByProvider] = React.useState<
    Record<string, CheckinNotifyModeValue>
  >({});
  const [notifyChannelsByProvider, setNotifyChannelsByProvider] = React.useState<
    Record<string, string[]>
  >({});
  const [channelSearch, setChannelSearch] = React.useState('');
  const [saving, setSaving] = React.useState(false);
  const [saveError, setSaveError] = React.useState<string | null>(null);

  // Reset only when the dialog opens or switches plans, never when a background
  // snapshot refresh hands us a fresh object for the same plan.
  React.useEffect(() => {
    if (!open) {
      return;
    }
    setPlanName(plan?.name ?? '');
    setStartTime(plan?.startTime || DEFAULT_CHECKIN_START_TIME);
    setEndTime(plan?.endTime || DEFAULT_CHECKIN_END_TIME);
    const nextSelected = new Set<string>();
    const nextCustomStarts: Record<string, string> = {};
    const nextNotifyModes: Record<string, CheckinNotifyModeValue> = {};
    const nextNotifyChannels: Record<string, string[]> = {};
    for (const provider of plan?.providers ?? []) {
      const providerId = provider.providerId.trim();
      if (!providerId) {
        continue;
      }
      nextSelected.add(providerId);
      const rawCustom = (provider.customStartTime ?? '').trim();
      const parsedCustom = rawCustom ? parseHhmm(rawCustom) : null;
      nextCustomStarts[providerId] = parsedCustom === null ? '' : formatHhmm(parsedCustom);
      nextNotifyModes[providerId] = normalizeCheckinNotifyMode(provider.notifyMode);
      nextNotifyChannels[providerId] = normalizeCheckinNotifyChannelIds(
        provider.notifyChannelIds,
      );
    }
    setSelectedProviderIds(nextSelected);
    setCustomStartByProvider(nextCustomStarts);
    setNotifyModeByProvider(nextNotifyModes);
    setNotifyChannelsByProvider(nextNotifyChannels);
    setChannelSearch('');
    setSaving(false);
    setSaveError(null);
  }, [open, plan?.id]);

  const providerById = React.useMemo(
    () => new Map(providers.map((provider) => [provider.id, provider])),
    [providers],
  );

  const notifyChannelKindLabel = React.useCallback((kind: string): string => {
    switch (kind) {
      case 'wecom':
        return t('plugins.tasks.notify.kindWecom');
      case 'dingtalk':
        return t('plugins.tasks.notify.kindDingtalk');
      case 'webhook':
        return t('plugins.tasks.notify.kindWebhook');
      case 'telegram':
        return t('plugins.tasks.notify.kindTelegram');
      case 'bark':
        return t('plugins.tasks.notify.kindBark');
      default:
        return kind;
    }
  }, [t]);

  const notifyModeOptions = React.useMemo<
    Array<{ value: CheckinNotifyModeValue; label: string }>
  >(
    () => [
      { value: 'off', label: t('plugins.checkin.notify.modeOff') },
      { value: 'on_failure', label: t('plugins.checkin.notify.modeOnFailure') },
      { value: 'always', label: t('plugins.checkin.notify.modeAlways') },
    ],
    [t],
  );

  const notifyChannelOptions = React.useMemo(() => {
    const desktopSuffix = notifySettings && !notifySettings.desktop.enabled
      ? t('plugins.checkin.notify.disabledSuffix')
      : '';
    const options: Array<{ value: string; label: string }> = [
      {
        value: CHECKIN_DESKTOP_NOTIFY_CHANNEL_ID,
        label: `${t('plugins.checkin.notify.desktopOption')}${desktopSuffix}`,
      },
    ];
    for (const channel of notifySettings?.channels ?? []) {
      const kindLabel = notifyChannelKindLabel(channel.kind);
      const name = channel.name.trim() || kindLabel;
      options.push({
        value: channel.id,
        label: `${kindLabel}: ${name}${
          channel.enabled ? '' : t('plugins.checkin.notify.disabledSuffix')
        }`,
      });
    }
    return options;
  }, [notifyChannelKindLabel, notifySettings, t]);

  const notifyChannelOptionValues = React.useMemo(
    () => new Set(notifyChannelOptions.map((option) => option.value)),
    [notifyChannelOptions],
  );

  const channelCandidates = React.useMemo<ChannelCandidate[]>(() => {
    const rows: ChannelCandidate[] = [];
    const seen = new Set<string>();
    for (const provider of providers) {
      if (!provider.checkin) {
        continue;
      }
      const providerId = provider.id.trim();
      if (!providerId || seen.has(providerId)) {
        continue;
      }
      seen.add(providerId);
      rows.push({
        providerId,
        name: provider.name?.trim() || providerId,
        icon: provider.icon ?? '',
        loaded: true,
      });
    }
    // Keep channels already stored on the edited plan even when the plugin is
    // not loaded right now, so they can still be inspected or removed.
    for (const planProvider of plan?.providers ?? []) {
      const providerId = planProvider.providerId.trim();
      if (!providerId || seen.has(providerId)) {
        continue;
      }
      seen.add(providerId);
      const loadedProvider = providerById.get(providerId);
      rows.push({
        providerId,
        name: loadedProvider?.name?.trim() || providerId,
        icon: loadedProvider?.icon ?? '',
        loaded: Boolean(loadedProvider),
      });
    }
    return rows;
  }, [plan?.providers, providerById, providers]);

  const enabledAccountCountByProvider = React.useMemo(() => {
    const counts: Record<string, number> = {};
    for (const account of accounts) {
      if (account.enabled) {
        counts[account.provider] = (counts[account.provider] ?? 0) + 1;
      }
    }
    return counts;
  }, [accounts]);

  const vendorUntilByProvider = React.useMemo(() => {
    const latest: Record<string, { timestamp: number; text: string }> = {};
    for (const overview of snapshot?.plans ?? []) {
      for (const slot of overview.slots) {
        const rawUntil = (slot.lastCheckinUntil ?? '').trim();
        if (!rawUntil) {
          continue;
        }
        const formatted = formatBeijingShortTime(rawUntil);
        if (!formatted) {
          continue;
        }
        const parsed = Date.parse(rawUntil);
        const timestamp = Number.isFinite(parsed) ? parsed : 0;
        const current = latest[slot.providerId];
        if (!current || timestamp > current.timestamp) {
          latest[slot.providerId] = { timestamp, text: formatted };
        }
      }
    }
    const result = new Map<string, string>();
    for (const [providerId, entry] of Object.entries(latest)) {
      result.set(providerId, entry.text);
    }
    return result;
  }, [snapshot]);

  const startMinutes = parseHhmm(startTime);
  const endMinutes = parseHhmm(endTime);
  const timeError = React.useMemo(() => {
    if (startMinutes === null) {
      return t('plugins.checkin.editor.invalidStartTime');
    }
    if (endMinutes === null) {
      return t('plugins.checkin.editor.invalidEndTime');
    }
    if (endMinutes < startMinutes) {
      return t('plugins.checkin.editor.endBeforeStart');
    }
    return null;
  }, [endMinutes, startMinutes, t]);

  const defaultWindow = React.useMemo(
    () => resolvePlanProviderWindow(startTime, endTime),
    [endTime, startTime],
  );
  const defaultWindowLabel = `${defaultWindow.start}–${defaultWindow.end}`;

  const trimmedSearch = channelSearch.trim().toLowerCase();
  const filteredCandidates = React.useMemo(() => {
    if (!trimmedSearch) {
      return channelCandidates;
    }
    return channelCandidates.filter(
      (candidate) =>
        candidate.name.toLowerCase().includes(trimmedSearch)
        || candidate.providerId.toLowerCase().includes(trimmedSearch),
    );
  }, [channelCandidates, trimmedSearch]);

  const conflictMap = React.useMemo(
    () => findProviderPlanConflicts(
      plans,
      plan?.id ?? null,
      channelCandidates.map((candidate) => candidate.providerId),
    ),
    [channelCandidates, plan?.id, plans],
  );

  const selectedConflictCount = React.useMemo(
    () => Object.keys(conflictMap).filter((providerId) => selectedProviderIds.has(providerId)).length,
    [conflictMap, selectedProviderIds],
  );

  const invalidCustomProviderIds = React.useMemo(() => {
    const invalid = new Set<string>();
    for (const providerId of selectedProviderIds) {
      const raw = (customStartByProvider[providerId] ?? '').trim();
      if (raw && parseHhmm(raw) === null) {
        invalid.add(providerId);
      }
    }
    return invalid;
  }, [customStartByProvider, selectedProviderIds]);

  const previewGroups = React.useMemo(
    () => buildPlanWindowPreviewGroups(
      startTime,
      endTime,
      channelCandidates
        .filter((candidate) => selectedProviderIds.has(candidate.providerId))
        .map((candidate) => ({
          providerId: candidate.providerId,
          name: candidate.name,
          customStartTime: (customStartByProvider[candidate.providerId] ?? '').trim() || null,
        })),
    ),
    [channelCandidates, customStartByProvider, endTime, selectedProviderIds, startTime],
  );

  const allVisibleSelected = filteredCandidates.length > 0
    && filteredCandidates.every((candidate) => selectedProviderIds.has(candidate.providerId));
  const canSave = !saving && !timeError && invalidCustomProviderIds.size === 0;

  const handleToggleProvider = (providerId: string, checked: boolean) => {
    setSaveError(null);
    setSelectedProviderIds((current) => {
      const next = new Set(current);
      if (checked) {
        next.add(providerId);
      } else {
        next.delete(providerId);
      }
      return next;
    });
  };

  const handleSelectAllVisible = () => {
    setSaveError(null);
    setSelectedProviderIds((current) => {
      const next = new Set(current);
      for (const candidate of filteredCandidates) {
        next.add(candidate.providerId);
      }
      return next;
    });
  };

  const handleClearSelection = () => {
    setSaveError(null);
    setSelectedProviderIds(new Set());
  };

  const handleCustomStartChange = (providerId: string, value: string) => {
    setSaveError(null);
    setCustomStartByProvider((current) => ({ ...current, [providerId]: value }));
  };

  const handleCustomStartBlur = (providerId: string) => {
    setCustomStartByProvider((current) => {
      const raw = current[providerId] ?? '';
      const trimmed = raw.trim();
      if (!trimmed) {
        return raw === '' ? current : { ...current, [providerId]: '' };
      }
      const parsed = parseHhmm(trimmed);
      if (parsed === null) {
        return current;
      }
      const formatted = formatHhmm(parsed);
      return current[providerId] === formatted
        ? current
        : { ...current, [providerId]: formatted };
    });
  };

  const handleNotifyModeChange = (
    providerId: string,
    mode: CheckinNotifyModeValue,
  ) => {
    setSaveError(null);
    setNotifyModeByProvider((current) => ({ ...current, [providerId]: mode }));
  };

  const handleNotifyChannelsChange = (providerId: string, ids: string[]) => {
    setSaveError(null);
    setNotifyChannelsByProvider((current) => ({
      ...current,
      [providerId]: normalizeCheckinNotifyChannelIds(ids),
    }));
  };

  const handleSave = async () => {
    if (!canSave || startMinutes === null || endMinutes === null) {
      return;
    }
    setSaving(true);
    setSaveError(null);
    const normalizedProviders = channelCandidates
      .filter((candidate) => selectedProviderIds.has(candidate.providerId))
      .map((candidate) => {
        const raw = (customStartByProvider[candidate.providerId] ?? '').trim();
        const parsed = raw ? parseHhmm(raw) : null;
        return {
          providerId: candidate.providerId,
          customStartTime: parsed === null ? null : formatHhmm(parsed),
          notifyMode: normalizeCheckinNotifyMode(
            notifyModeByProvider[candidate.providerId],
          ),
          notifyChannelIds: normalizeCheckinNotifyChannelIds(
            notifyChannelsByProvider[candidate.providerId],
          ),
        };
      });
    const input: CheckinPlanInput = {
      id: plan?.id ?? null,
      name: planName.trim(),
      enabled: plan?.enabled ?? true,
      startTime: formatHhmm(startMinutes),
      endTime: formatHhmm(endMinutes),
      providers: normalizedProviders,
    };
    try {
      const saved = await upsertCheckinPlan(input);
      message.success(t('plugins.checkin.editor.saveSuccess'));
      await onSaved(saved);
      onClose();
    } catch (error) {
      setSaveError(
        t('plugins.checkin.editor.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  const renderChannelRow = (candidate: ChannelCandidate) => {
    const selected = selectedProviderIds.has(candidate.providerId);
    const rawCustomStart = customStartByProvider[candidate.providerId] ?? '';
    const trimmedCustomStart = rawCustomStart.trim();
    const customMinutes = trimmedCustomStart ? parseHhmm(trimmedCustomStart) : null;
    const hasCustomError = selected
      && trimmedCustomStart !== ''
      && customMinutes === null;
    const effectiveWindow = resolvePlanProviderWindow(
      startTime,
      endTime,
      customMinutes === null ? null : formatHhmm(customMinutes),
    );
    const accountCount = enabledAccountCountByProvider[candidate.providerId] ?? 0;
    const conflict = conflictMap[candidate.providerId];
    const conflictPlanName = conflict
      ? (conflict.planName || t('plugins.checkin.defaultPlanName'))
      : '';
    const vendorUntil = vendorUntilByProvider.get(candidate.providerId);
    const notifyMode = normalizeCheckinNotifyMode(notifyModeByProvider[candidate.providerId]);
    const notifyChannelIds = normalizeCheckinNotifyChannelIds(
      notifyChannelsByProvider[candidate.providerId],
    );
    const notifyTargetStatus = resolveCheckinNotifyTargetStatus(
      notifyMode,
      notifyChannelIds,
      notifySettings,
    );
    const showNotifyTargetWarning = notifyMode !== 'off'
      && notifyTargetStatus.settingsLoaded
      && !notifyTargetStatus.hasEnabledTarget;
    const fallbackNotifyChannelOptions = notifyChannelIds
      .filter((id) => !notifyChannelOptionValues.has(id))
      .map((id) => ({
        value: id,
        label: notifySettings
          ? t('plugins.checkin.notify.deletedOption', { id })
          : id,
      }));
    const notifyChannelSelectOptions = fallbackNotifyChannelOptions.length > 0
      ? [...notifyChannelOptions, ...fallbackNotifyChannelOptions]
      : notifyChannelOptions;

    const hasCustomStart = selected && customMinutes !== null;
    let windowBadgeLabel = t('plugins.checkin.editor.defaultWindowBadge', {
      window: defaultWindowLabel,
    });
    let windowBadgeModifier = '';
    if (hasCustomError) {
      windowBadgeLabel = trimmedCustomStart;
      windowBadgeModifier = styles.channelWindowBadgeError;
    } else if (hasCustomStart) {
      windowBadgeLabel = `${effectiveWindow.start}–${effectiveWindow.end}`;
      windowBadgeModifier = styles.channelWindowBadgeCustom;
    }

    return (
      <div
        key={candidate.providerId}
        className={`${styles.channelRow} ${selected ? styles.channelRowSelected : ''}`}
      >
        <div className={styles.channelRowMain}>
          <Checkbox
            checked={selected}
            disabled={saving}
            aria-label={candidate.name}
            onChange={(event) => handleToggleProvider(candidate.providerId, event.target.checked)}
          />
          <PluginIcon icon={candidate.icon} name={candidate.name} size={24} />
          <div className={styles.channelInfo}>
            <div className={styles.channelNameRow}>
              <span className={styles.channelName} title={candidate.name}>
                {candidate.name}
              </span>
              <span className={accountCount === 0 ? styles.channelAccountMuted : styles.channelAccountMeta}>
                {accountCount === 0
                  ? t('plugins.checkin.editor.noAccounts')
                  : t('plugins.checkin.editor.accountCount', { count: accountCount })}
              </span>
            </div>
            {conflict ? (
              <span className={styles.conflictHint}>
                <CornerDownRight size={11} aria-hidden="true" />
                <span>{t('plugins.checkin.editor.conflictRow', { plan: conflictPlanName })}</span>
              </span>
            ) : null}
            {vendorUntil ? (
              <span className={styles.vendorHint}>
                <Clock size={11} aria-hidden="true" />
                <span>{t('plugins.checkin.editor.vendorUntil', { time: vendorUntil })}</span>
              </span>
            ) : null}
          </div>
          {selected ? (
            <span className={`${styles.channelWindowBadge} ${windowBadgeModifier}`}>
              {windowBadgeLabel}
            </span>
          ) : null}
        </div>
        {selected ? (
          <>
            <div className={styles.channelConfigRow}>
              <div className={styles.channelConfigGroup}>
                <span className={styles.configLabel}>
                  <Clock size={12} aria-hidden="true" />
                  <span>{t('plugins.checkin.editor.startShortLabel')}</span>
                </span>
                <Input
                  className={styles.customStartInput}
                  value={rawCustomStart}
                  allowClear
                  maxLength={5}
                  disabled={saving}
                  placeholder={t('plugins.checkin.editor.customStartPlaceholder')}
                  aria-label={t('plugins.checkin.editor.customStartAria', { name: candidate.name })}
                  status={hasCustomError ? 'error' : undefined}
                  onChange={(event) => handleCustomStartChange(candidate.providerId, event.target.value)}
                  onBlur={() => handleCustomStartBlur(candidate.providerId)}
                  onPressEnter={() => handleCustomStartBlur(candidate.providerId)}
                />
              </div>
              <div className={styles.channelConfigGroup}>
                <span className={styles.configLabel}>
                  <Bell size={12} aria-hidden="true" />
                  <span>{t('plugins.checkin.notify.rowLabel')}</span>
                </span>
                <Select<CheckinNotifyModeValue>
                  className={styles.notifyModeSelect}
                  value={notifyMode}
                  disabled={saving}
                  popupMatchSelectWidth={false}
                  aria-label={t('plugins.checkin.notify.modeAria', { name: candidate.name })}
                  options={notifyModeOptions}
                  onChange={(value) => handleNotifyModeChange(candidate.providerId, value)}
                />
              </div>
              {notifyMode !== 'off' ? (
                <Select
                  mode="multiple"
                  className={styles.notifyChannelSelect}
                  value={notifyChannelIds}
                  disabled={saving}
                  allowClear
                  maxTagCount="responsive"
                  popupMatchSelectWidth={false}
                  placeholder={t('plugins.checkin.notify.channelsPlaceholder')}
                  aria-label={t('plugins.checkin.notify.channelsAria', { name: candidate.name })}
                  options={notifyChannelSelectOptions}
                  onChange={(values: string[]) =>
                    handleNotifyChannelsChange(candidate.providerId, values ?? [])}
                />
              ) : null}
            </div>
            {hasCustomError ? (
              <div className={styles.customErrorRow} role="alert">
                {t('plugins.checkin.editor.invalidCustomStart')}
              </div>
            ) : null}
            {showNotifyTargetWarning ? (
              <div className={styles.notifyWarningRow}>
                <span className={styles.notifyWarningText}>
                  <CircleAlert size={12} aria-hidden="true" />
                  <span>{t('plugins.checkin.notify.noEnabledTargets')}</span>
                </span>
                {onOpenNotifySettings ? (
                  <button
                    type="button"
                    className={styles.notifyWarningAction}
                    disabled={saving}
                    onClick={onOpenNotifySettings}
                  >
                    {t('plugins.checkin.notify.goConfigure')}
                  </button>
                ) : null}
              </div>
            ) : null}
          </>
        ) : null}
      </div>
    );
  };

  return (
    <Modal
      open={open}
      onCancel={saving ? undefined : onClose}
      width="min(1020px, 94vw)"
      footer={null}
      title={plan
        ? t('plugins.checkin.editor.editTitle')
        : t('plugins.checkin.editor.newTitle')}
      rootClassName={`${styles.modalRoot} ${styles.editorModalRoot}`}
      mask={{ closable: !saving }}
      closable={!saving}
      // Its sibling CheckinOrchestrationModal sets zIndex 1100 and this modal
      // renders outside its ZIndexContext, so it needs an explicit higher
      // z-index to stay on top.
      zIndex={1200}
    >
      <div className={styles.editorContent}>
        <div className={styles.editorBody}>
          <div className={styles.editorLeft}>
            <section className={styles.editorSection}>
              <h3 className={styles.sectionTitle}>{t('plugins.checkin.editor.basicSection')}</h3>
              <div className={styles.formFieldRow}>
                <label className={styles.formLabel} htmlFor="checkin-plan-name">
                  {t('plugins.checkin.editor.name')}
                </label>
                <Input
                  id="checkin-plan-name"
                  className={styles.formControl}
                  value={planName}
                  maxLength={60}
                  disabled={saving}
                  placeholder={t('plugins.checkin.editor.namePlaceholder')}
                  onChange={(event) => {
                    setSaveError(null);
                    setPlanName(event.target.value);
                  }}
                />
              </div>
              <div className={styles.formFieldRow}>
                <label className={styles.formLabel} htmlFor="checkin-plan-start">
                  {t('plugins.checkin.editor.startTime')}
                </label>
                <div className={styles.timeControl}>
                  <Input
                    id="checkin-plan-start"
                    className={styles.timeInput}
                    value={startTime}
                    maxLength={5}
                    disabled={saving}
                    placeholder={t('plugins.checkin.editor.timePlaceholder')}
                    status={startMinutes === null ? 'error' : undefined}
                    onChange={(event) => {
                      setSaveError(null);
                      setStartTime(event.target.value);
                    }}
                  />
                </div>
              </div>
              <div className={styles.formFieldRow}>
                <label className={styles.formLabel} htmlFor="checkin-plan-end">
                  {t('plugins.checkin.editor.endTime')}
                </label>
                <div className={styles.timeControl}>
                  <Input
                    id="checkin-plan-end"
                    className={styles.timeInput}
                    value={endTime}
                    maxLength={5}
                    disabled={saving}
                    placeholder={t('plugins.checkin.editor.timePlaceholder')}
                    status={endMinutes === null || (startMinutes !== null && endMinutes < startMinutes)
                      ? 'error'
                      : undefined}
                    onChange={(event) => {
                      setSaveError(null);
                      setEndTime(event.target.value);
                    }}
                  />
                </div>
              </div>
              <p className={styles.formHint}>{t('plugins.checkin.editor.timeHint')}</p>
              {timeError ? (
                <div className={styles.fieldError} role="alert">
                  {timeError}
                </div>
              ) : null}
            </section>

            <section className={styles.editorSection}>
              <div className={styles.sectionHeaderRow}>
                <h3 className={styles.sectionTitle}>
                  {t('plugins.checkin.editor.channelsSection')}
                </h3>
                <div className={styles.sectionHeaderActions}>
                  <span className={styles.sectionMeta}>
                    {t('plugins.checkin.editor.selectedCount', {
                      selected: selectedProviderIds.size,
                      total: channelCandidates.length,
                    })}
                  </span>
                  {onOpenNotifySettings ? (
                    <button
                      type="button"
                      className={styles.textButton}
                      disabled={saving}
                      onClick={onOpenNotifySettings}
                    >
                      <Bell size={13} aria-hidden="true" />
                      <span>{t('plugins.checkin.notify.manageChannelsAction')}</span>
                    </button>
                  ) : null}
                </div>
              </div>
              <div className={styles.channelToolbar}>
                <Input
                  allowClear
                  value={channelSearch}
                  disabled={saving}
                  prefix={<Search size={14} aria-hidden="true" />}
                  placeholder={t('plugins.checkin.editor.searchPlaceholder')}
                  className={styles.channelSearch}
                  onChange={(event) => setChannelSearch(event.target.value)}
                />
                <div className={styles.channelToolbarActions}>
                  <button
                    type="button"
                    className={styles.smallButton}
                    disabled={saving || filteredCandidates.length === 0 || allVisibleSelected}
                    onClick={handleSelectAllVisible}
                  >
                    {t('plugins.checkin.editor.selectAll')}
                  </button>
                  <button
                    type="button"
                    className={styles.smallButton}
                    disabled={saving || selectedProviderIds.size === 0}
                    onClick={handleClearSelection}
                  >
                    <X size={12} aria-hidden="true" />
                    <span>{t('plugins.checkin.editor.clearSelection')}</span>
                  </button>
                </div>
              </div>
              {selectedConflictCount > 0 ? (
                <InlineNotice
                  type="warning"
                  title={t('plugins.checkin.editor.conflictNotice', { count: selectedConflictCount })}
                />
              ) : null}
              <div className={styles.channelList}>
                {channelCandidates.length === 0 ? (
                  <div className={styles.channelEmpty}>
                    {t('plugins.checkin.editor.noChannels')}
                  </div>
                ) : filteredCandidates.length === 0 ? (
                  <div className={styles.channelEmpty}>
                    {t('plugins.checkin.editor.channelsEmpty')}
                  </div>
                ) : (
                  filteredCandidates.map(renderChannelRow)
                )}
              </div>
            </section>
          </div>

          <aside className={styles.previewPane} aria-label={t('plugins.checkin.editor.previewTitle')}>
            <div className={styles.previewHead}>
              <h3 className={styles.sectionTitle}>
                {t('plugins.checkin.editor.previewTitle')}
              </h3>
              <p className={styles.previewSubtitle}>
                {t('plugins.checkin.editor.previewSubtitle')}
              </p>
            </div>
            <div className={styles.previewGroups}>
              {previewGroups.length === 0 ? (
                <div className={styles.previewEmpty}>
                  <CalendarClock size={20} aria-hidden="true" />
                  <span>{t('plugins.checkin.editor.previewEmpty')}</span>
                </div>
              ) : (
                previewGroups.map((group) => (
                  <div
                    key={`${group.windowStart}-${group.windowEnd}`}
                    className={styles.previewGroup}
                  >
                    <div className={styles.previewGroupHead}>
                      <span className={styles.previewTime}>{group.label}</span>
                      <span className={styles.previewCount}>
                        {t('plugins.checkin.editor.previewGroupCount', {
                          count: group.providers.length,
                        })}
                      </span>
                    </div>
                    <div className={styles.previewProviders}>
                      {group.providers.map((provider) => (
                        <div key={provider.providerId} className={styles.previewProvider}>
                          <PluginIcon
                            icon={providerById.get(provider.providerId)?.icon ?? ''}
                            name={provider.name}
                            size={18}
                          />
                          <span title={provider.name}>{provider.name}</span>
                        </div>
                      ))}
                    </div>
                  </div>
                ))
              )}
            </div>
            <p className={styles.previewFootnote}>
              {t('plugins.checkin.editor.previewFootnote')}
            </p>
          </aside>
        </div>

        {saveError ? (
          <InlineNotice type="error" title={saveError} />
        ) : null}

        <div className={styles.editorFooter}>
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
            disabled={!canSave}
            onClick={() => void handleSave()}
          >
            <Save size={14} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.checkin.editor.saving')
                : t('plugins.checkin.editor.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CheckinPlanEditorModal;
