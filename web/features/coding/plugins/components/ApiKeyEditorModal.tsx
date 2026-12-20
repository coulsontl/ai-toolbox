import React from 'react';
import { Input, Modal, Select } from 'antd';
import {
  Ban,
  CheckCircle2,
  Layers,
  Save,
  Search,
  Server,
  Wrench,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  createPluginApiKey,
  updatePluginApiKey,
  type PluginApiKeyAccessScope,
  type PluginApiKeyView,
} from '@/services';
import {
  BUILTIN_SEARCH_MCP_TOOLS,
  applyApiKeyPermissionPreset,
  detectApiKeyPermissionPreset,
  formatAllowedIpsInput,
  parseAllowedIpsInput,
  resolveEffectiveChannelScope,
  resolveEffectiveToolScope,
  type ApiKeyPermissionPreset,
  type ApiKeyToolOption,
} from '../utils/apiKeyHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import modalStyles from './PluginModals.module.less';
import styles from './ApiKeyModals.module.less';

/** One selectable allowed-channel entry in the editor. */
export interface ApiKeyChannelOption {
  id: string;
  name: string;
  source: 'plugin' | 'custom';
  enabled: boolean;
  tags?: string[];
}

export interface ApiKeyEditorSavedResult {
  item: PluginApiKeyView;
  /** Present after creation; the parent opens the reveal modal with it. */
  secretKey?: string;
}

interface ApiKeyEditorModalProps {
  open: boolean;
  /** `null` creates a new key; otherwise edits that record. */
  apiKey: PluginApiKeyView | null;
  channels: ApiKeyChannelOption[];
  /** Built-in search tools plus the plugin MCP tools currently exposed. */
  toolOptions: ApiKeyToolOption[];
  onClose: () => void;
  onSaved: (result: ApiKeyEditorSavedResult) => void;
}

const SCOPE_OPTIONS: PluginApiKeyAccessScope[] = ['all', 'selected', 'none'];

const ScopeSegmented: React.FC<{
  value: PluginApiKeyAccessScope;
  ariaLabel: string;
  onChange: (value: PluginApiKeyAccessScope) => void;
}> = ({ value, ariaLabel, onChange }) => {
  const { t } = useTranslation();

  const labelFor = (scope: PluginApiKeyAccessScope): string => {
    if (scope === 'all') {
      return t('plugins.apiKeys.editor.scopeAll');
    }
    if (scope === 'selected') {
      return t('plugins.apiKeys.editor.scopeSelected');
    }
    return t('plugins.apiKeys.editor.scopeNone');
  };

  return (
    <div className={styles.scopeSegment} role="group" aria-label={ariaLabel}>
      {SCOPE_OPTIONS.map((scope) => (
        <button
          key={scope}
          type="button"
          className={`${styles.scopeSegmentButton} ${
            value === scope ? styles.scopeSegmentButtonActive : ''
          }`}
          aria-pressed={value === scope}
          onClick={() => onChange(scope)}
        >
          {labelFor(scope)}
        </button>
      ))}
    </div>
  );
};

const ScopeStateBox: React.FC<{
  tone: 'ok' | 'off';
  icon: React.ReactNode;
  text: string;
}> = ({ tone, icon, text }) => (
  <div className={styles.scopeStateBox}>
    <span
      className={`${styles.scopeStateIcon} ${
        tone === 'ok' ? styles.scopeStateIconOk : styles.scopeStateIconOff
      }`}
      aria-hidden="true"
    >
      {icon}
    </span>
    <span className={styles.scopeStateText}>{text}</span>
  </div>
);

interface SelectOption {
  value: string;
  label: string;
}

const ApiKeyEditorModal: React.FC<ApiKeyEditorModalProps> = ({
  open,
  apiKey,
  channels,
  toolOptions,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();

  const [name, setName] = React.useState('');
  const [remark, setRemark] = React.useState('');
  const [channelScope, setChannelScope] = React.useState<PluginApiKeyAccessScope>('all');
  const [selectedChannels, setSelectedChannels] = React.useState<string[]>([]);
  const [toolScope, setToolScope] = React.useState<PluginApiKeyAccessScope>('all');
  const [selectedTools, setSelectedTools] = React.useState<string[]>([]);
  const [allowedIpsText, setAllowedIpsText] = React.useState('');
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    setName(apiKey?.name ?? '');
    setRemark(apiKey?.remark ?? '');
    const initialChannelScope = apiKey ? resolveEffectiveChannelScope(apiKey) : 'all';
    const initialToolScope = apiKey ? resolveEffectiveToolScope(apiKey) : 'all';
    setChannelScope(initialChannelScope);
    setSelectedChannels(
      initialChannelScope === 'selected' ? (apiKey?.allowedChannelIds ?? []) : [],
    );
    setToolScope(initialToolScope);
    setSelectedTools(
      initialToolScope === 'selected' ? (apiKey?.allowedToolNames ?? []) : [],
    );
    setAllowedIpsText(formatAllowedIpsInput(apiKey?.allowedIps ?? []));
    setSaving(false);
    setFormError(null);
  }, [apiKey, open]);

  const channelById = React.useMemo(
    () => new Map(channels.map((channel) => [channel.id, channel])),
    [channels],
  );

  const toolOptionByName = React.useMemo(
    () => new Map(toolOptions.map((option) => [option.mcpName, option])),
    [toolOptions],
  );

  const builtinToolOptions = React.useMemo<ApiKeyToolOption[]>(() => {
    const byName = new Map(
      toolOptions
        .filter((option) => option.source === 'builtin-search')
        .map((option) => [option.mcpName, option]),
    );
    return BUILTIN_SEARCH_MCP_TOOLS.map((mcpName) => byName.get(mcpName) ?? {
      mcpName,
      label: mcpName,
      description: '',
      source: 'builtin-search' as const,
      available: true,
    });
  }, [toolOptions]);

  const pluginToolOptions = React.useMemo<ApiKeyToolOption[]>(() => {
    const builtinNames = new Set<string>(BUILTIN_SEARCH_MCP_TOOLS);
    const seen = new Set<string>();
    const options: ApiKeyToolOption[] = [];
    for (const option of toolOptions) {
      if (option.source !== 'plugin') {
        continue;
      }
      const mcpName = option.mcpName.trim();
      if (!mcpName || builtinNames.has(mcpName) || seen.has(mcpName)) {
        continue;
      }
      seen.add(mcpName);
      options.push({ ...option, mcpName });
    }
    return options;
  }, [toolOptions]);

  const unavailableToolNames = React.useMemo(() => {
    const known = new Set<string>(BUILTIN_SEARCH_MCP_TOOLS);
    for (const option of pluginToolOptions) {
      if (option.available) {
        known.add(option.mcpName);
      }
    }
    return selectedTools.filter((toolName) => !known.has(toolName));
  }, [pluginToolOptions, selectedTools]);

  const toolSearchTextByName = React.useMemo(() => {
    const searchTextByName = new Map<string, string>();
    for (const option of [...builtinToolOptions, ...pluginToolOptions]) {
      searchTextByName.set(
        option.mcpName,
        [
          option.mcpName,
          option.label,
          option.description,
          option.pluginName ?? '',
        ].join(' ').toLowerCase(),
      );
    }
    for (const toolName of unavailableToolNames) {
      searchTextByName.set(toolName, toolName.toLowerCase());
    }
    return searchTextByName;
  }, [builtinToolOptions, pluginToolOptions, unavailableToolNames]);

  const channelGroups = React.useMemo(() => {
    const knownIds = new Set(channels.map((channel) => channel.id));
    const pluginOptions: SelectOption[] = channels
      .filter((channel) => channel.source === 'plugin')
      .map((channel) => ({
        value: channel.id,
        label: channel.name,
      }));
    const customOptions: SelectOption[] = channels
      .filter((channel) => channel.source === 'custom')
      .map((channel) => ({
        value: channel.id,
        label: channel.enabled
          ? channel.name
          : `${channel.name}${t('plugins.apiKeys.editor.channelDisabledSuffix')}`,
      }));
    // A key can still reference a channel that was deleted after it was
    // created; keep the id selectable so the reader can see and remove it.
    const missingOptions: SelectOption[] = selectedChannels
      .filter((id) => !knownIds.has(id))
      .map((id) => ({
        value: id,
        label: t('plugins.apiKeys.editor.channelUnavailable', { id }),
      }));

    const groups: Array<{ label: string; options: SelectOption[] }> = [];
    if (pluginOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupPlugin'),
        options: pluginOptions,
      });
    }
    if (customOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupCustom'),
        options: customOptions,
      });
    }
    if (missingOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupMissing'),
        options: missingOptions,
      });
    }
    return groups;
  }, [channels, selectedChannels, t]);

  const toolGroups = React.useMemo(() => {
    const groups: Array<{ label: string; options: SelectOption[] }> = [];
    if (builtinToolOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.toolGroupBuiltin'),
        options: builtinToolOptions.map((option) => ({
          value: option.mcpName,
          label: option.mcpName,
        })),
      });
    }
    if (pluginToolOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.toolGroupPlugin'),
        options: pluginToolOptions.map((option) => ({
          value: option.mcpName,
          label: option.mcpName,
        })),
      });
    }
    if (unavailableToolNames.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.toolGroupUnavailable'),
        options: unavailableToolNames.map((toolName) => ({
          value: toolName,
          label: toolName,
        })),
      });
    }
    return groups;
  }, [builtinToolOptions, pluginToolOptions, t, unavailableToolNames]);

  const activePreset = detectApiKeyPermissionPreset(
    channelScope,
    selectedChannels,
    toolScope,
    selectedTools,
  );

  const presetEntries: Array<{
    id: ApiKeyPermissionPreset;
    icon: React.ReactNode;
    title: string;
    description: string;
  }> = [
    {
      id: 'search_only',
      icon: <Search size={15} aria-hidden="true" />,
      title: t('plugins.apiKeys.editor.presets.searchOnly'),
      description: t('plugins.apiKeys.editor.presets.searchOnlyDesc'),
    },
    {
      id: 'full',
      icon: <Layers size={15} aria-hidden="true" />,
      title: t('plugins.apiKeys.editor.presets.full'),
      description: t('plugins.apiKeys.editor.presets.fullDesc'),
    },
    {
      id: 'channels_only',
      icon: <Server size={15} aria-hidden="true" />,
      title: t('plugins.apiKeys.editor.presets.channelsOnly'),
      description: t('plugins.apiKeys.editor.presets.channelsOnlyDesc'),
    },
    {
      id: 'tools_only',
      icon: <Wrench size={15} aria-hidden="true" />,
      title: t('plugins.apiKeys.editor.presets.toolsOnly'),
      description: t('plugins.apiKeys.editor.presets.toolsOnlyDesc'),
    },
  ];

  const searchToolsAllSelected = BUILTIN_SEARCH_MCP_TOOLS.every((toolName) =>
    selectedTools.includes(toolName));

  const handleApplyPreset = (preset: ApiKeyPermissionPreset) => {
    const next = applyApiKeyPermissionPreset(preset);
    setChannelScope(next.channelScope);
    setSelectedChannels(next.allowedChannelIds);
    setToolScope(next.toolScope);
    setSelectedTools(next.allowedToolNames);
    setFormError(null);
  };

  const handleChannelScopeChange = (nextScope: PluginApiKeyAccessScope) => {
    setChannelScope(nextScope);
    if (nextScope !== 'selected') {
      setSelectedChannels([]);
    }
    setFormError(null);
  };

  const handleToolScopeChange = (nextScope: PluginApiKeyAccessScope) => {
    setToolScope(nextScope);
    if (nextScope !== 'selected') {
      setSelectedTools([]);
    }
    setFormError(null);
  };

  const handleSelectSearchTools = () => {
    setSelectedTools((current) => {
      const next = [...current];
      for (const toolName of BUILTIN_SEARCH_MCP_TOOLS) {
        if (!next.includes(toolName)) {
          next.push(toolName);
        }
      }
      return next;
    });
    setFormError(null);
  };

  const summaryChannelValue = React.useMemo(() => {
    if (channelScope === 'all') {
      return t('plugins.apiKeys.editor.summaryAll');
    }
    if (channelScope === 'none') {
      return t('plugins.apiKeys.editor.summaryDisabled');
    }
    if (selectedChannels.length === 0) {
      return t('plugins.apiKeys.editor.summaryUnset');
    }
    const names = selectedChannels.map((id) => channelById.get(id)?.name ?? id);
    if (names.length <= 2) {
      return names.join(', ');
    }
    return `${names.slice(0, 2).join(', ')} +${names.length - 2}`;
  }, [channelById, channelScope, selectedChannels, t]);

  const summaryToolValue = React.useMemo(() => {
    if (toolScope === 'all') {
      return t('plugins.apiKeys.editor.summaryAll');
    }
    if (toolScope === 'none') {
      return t('plugins.apiKeys.editor.summaryDisabled');
    }
    if (selectedTools.length === 0) {
      return t('plugins.apiKeys.editor.summaryUnset');
    }
    if (selectedTools.length <= 3) {
      return selectedTools.join(', ');
    }
    return `${selectedTools.slice(0, 3).join(', ')} +${selectedTools.length - 3}`;
  }, [selectedTools, t, toolScope]);

  const handleSave = async () => {
    const trimmedName = name.trim();
    if (!trimmedName) {
      setFormError(t('plugins.apiKeys.editor.nameRequired'));
      return;
    }
    if (channelScope === 'selected' && selectedChannels.length === 0) {
      setFormError(t('plugins.apiKeys.editor.channelsSelectionRequired'));
      return;
    }
    if (toolScope === 'selected' && selectedTools.length === 0) {
      setFormError(t('plugins.apiKeys.editor.toolsSelectionRequired'));
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const allowedIps = parseAllowedIpsInput(allowedIpsText);
      const allowedChannelIds = channelScope === 'selected' ? selectedChannels : [];
      const allowedToolNames = toolScope === 'selected' ? selectedTools : [];
      if (apiKey) {
        const item = await updatePluginApiKey({
          id: apiKey.id,
          name: trimmedName,
          remark: remark.trim(),
          channelScope,
          allowedChannelIds,
          toolScope,
          allowedToolNames,
          allowedIps,
        });
        onSaved({ item });
      } else {
        const created = await createPluginApiKey({
          name: trimmedName,
          remark: remark.trim(),
          channelScope,
          allowedChannelIds,
          toolScope,
          allowedToolNames,
          allowedIps,
        });
        onSaved({ item: created.item, secretKey: created.secretKey });
      }
    } catch (error) {
      setFormError(
        t('plugins.apiKeys.editor.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open}
      title={apiKey
        ? t('plugins.apiKeys.editor.editTitle')
        : t('plugins.apiKeys.editor.createTitle')}
      width="min(760px, 92vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        <div
          className={styles.presetGrid}
          role="group"
          aria-label={t('plugins.apiKeys.editor.presetsLabel')}
        >
          {presetEntries.map((entry) => (
            <button
              key={entry.id}
              type="button"
              className={`${styles.presetCard} ${
                activePreset === entry.id ? styles.presetCardActive : ''
              }`}
              aria-pressed={activePreset === entry.id}
              onClick={() => handleApplyPreset(entry.id)}
            >
              <span className={styles.presetIcon}>{entry.icon}</span>
              <span className={styles.presetBody}>
                <span className={styles.presetTitle}>{entry.title}</span>
                <span className={styles.presetDesc}>{entry.description}</span>
              </span>
            </button>
          ))}
        </div>

        <div className={styles.basicGrid}>
          <label className={styles.fieldGroup}>
            <span className={styles.fieldLabel}>
              {t('plugins.apiKeys.editor.name')}
              <span className={styles.requiredMark} aria-hidden="true">*</span>
            </span>
            <Input
              className={styles.textInput}
              value={name}
              maxLength={80}
              placeholder={t('plugins.apiKeys.editor.namePlaceholder')}
              aria-label={t('plugins.apiKeys.editor.name')}
              onChange={(event) => {
                setName(event.target.value);
                setFormError(null);
              }}
            />
          </label>
          <label className={styles.fieldGroup}>
            <span className={styles.fieldLabel}>
              {t('plugins.apiKeys.editor.remark')}
            </span>
            <Input
              className={styles.textInput}
              value={remark}
              maxLength={200}
              placeholder={t('plugins.apiKeys.editor.remarkPlaceholder')}
              aria-label={t('plugins.apiKeys.editor.remark')}
              onChange={(event) => setRemark(event.target.value)}
            />
          </label>
        </div>

        <div className={styles.scopeGrid}>
          <section
            className={styles.scopePanel}
            aria-label={t('plugins.apiKeys.editor.channelPanelTitle')}
          >
            <div className={styles.scopeHeader}>
              <span className={styles.scopeTitle}>
                <Server size={14} aria-hidden="true" />
                <span>{t('plugins.apiKeys.editor.channelPanelTitle')}</span>
              </span>
              <ScopeSegmented
                value={channelScope}
                ariaLabel={t('plugins.apiKeys.editor.channelScopeAria')}
                onChange={handleChannelScopeChange}
              />
            </div>
            <div className={styles.scopeBody}>
              {channelScope === 'all' ? (
                <ScopeStateBox
                  tone="ok"
                  icon={<CheckCircle2 size={14} />}
                  text={t('plugins.apiKeys.editor.channelAllHint')}
                />
              ) : null}
              {channelScope === 'none' ? (
                <ScopeStateBox
                  tone="off"
                  icon={<Ban size={14} />}
                  text={t('plugins.apiKeys.editor.channelNoneHint')}
                />
              ) : null}
              {channelScope === 'selected' ? (
                <div className={styles.formControlStack}>
                  <Select
                    mode="multiple"
                    allowClear
                    className={styles.selectWide}
                    value={selectedChannels}
                    options={channelGroups}
                    aria-label={t('plugins.apiKeys.editor.channels')}
                    showSearch={{
                      filterOption: (inputValue, option) => {
                        const needle = inputValue.trim().toLowerCase();
                        if (!needle) {
                          return true;
                        }
                        const optionRecord = option as {
                          value?: string | number;
                          label?: React.ReactNode;
                        } | undefined;
                        const channel = channelById.get(String(optionRecord?.value ?? ''));
                        const label = typeof optionRecord?.label === 'string'
                          ? optionRecord.label
                          : '';
                        const tags = channel?.tags ?? [];
                        return [label, ...tags].join(' ').toLowerCase().includes(needle);
                      },
                    }}
                    placeholder={t('plugins.apiKeys.editor.channelsPlaceholder')}
                    onChange={(values) => {
                      setSelectedChannels(values);
                      setFormError(null);
                    }}
                  />
                  <span className={modalStyles.sectionHint}>
                    {t('plugins.apiKeys.editor.channelsHint')}
                  </span>
                </div>
              ) : null}
            </div>
          </section>

          <section
            className={styles.scopePanel}
            aria-label={t('plugins.apiKeys.editor.toolPanelTitle')}
          >
            <div className={styles.scopeHeader}>
              <span className={styles.scopeTitle}>
                <Wrench size={14} aria-hidden="true" />
                <span>{t('plugins.apiKeys.editor.toolPanelTitle')}</span>
              </span>
              <ScopeSegmented
                value={toolScope}
                ariaLabel={t('plugins.apiKeys.editor.toolScopeAria')}
                onChange={handleToolScopeChange}
              />
            </div>
            <div className={styles.scopeBody}>
              {toolScope === 'all' ? (
                <ScopeStateBox
                  tone="ok"
                  icon={<CheckCircle2 size={14} />}
                  text={t('plugins.apiKeys.editor.toolAllHint')}
                />
              ) : null}
              {toolScope === 'none' ? (
                <ScopeStateBox
                  tone="off"
                  icon={<Ban size={14} />}
                  text={t('plugins.apiKeys.editor.toolNoneHint')}
                />
              ) : null}
              {toolScope === 'selected' ? (
                <div className={styles.formControlStack}>
                  <Select
                    mode="multiple"
                    allowClear
                    className={styles.selectWide}
                    value={selectedTools}
                    options={toolGroups}
                    aria-label={t('plugins.apiKeys.editor.toolsPlaceholder')}
                    showSearch={{
                      filterOption: (inputValue, option) => {
                        const needle = inputValue.trim().toLowerCase();
                        if (!needle) {
                          return true;
                        }
                        const optionRecord = option as {
                          value?: string | number;
                        } | undefined;
                        const toolName = String(optionRecord?.value ?? '');
                        const haystack = toolSearchTextByName.get(toolName)
                          ?? toolName.toLowerCase();
                        return haystack.includes(needle);
                      },
                    }}
                    optionRender={(option) => {
                      const toolName = String(option.value ?? '');
                      const tool = toolOptionByName.get(toolName);
                      if (!tool || tool.available === false) {
                        return (
                          <div className={styles.toolOption}>
                            <div className={styles.toolOptionHeader}>
                              <span className={styles.toolOptionName}>{toolName}</span>
                              <span
                                className={`${styles.toolOptionTag} ${styles.toolOptionTagMuted}`}
                              >
                                {t('plugins.apiKeys.editor.toolUnavailableTag')}
                              </span>
                            </div>
                          </div>
                        );
                      }
                      const meta = [
                        tool.label && tool.label !== tool.mcpName ? tool.label : '',
                        tool.pluginName ?? '',
                      ].filter(Boolean).join(' · ');
                      return (
                        <div className={styles.toolOption}>
                          <div className={styles.toolOptionHeader}>
                            <span className={styles.toolOptionName}>{tool.mcpName}</span>
                            {tool.source === 'builtin-search' ? (
                              <span className={styles.toolOptionTag}>
                                {t('plugins.apiKeys.editor.toolBuiltinTag')}
                              </span>
                            ) : null}
                            {meta ? (
                              <span className={styles.toolOptionMeta}>{meta}</span>
                            ) : null}
                          </div>
                          {tool.description ? (
                            <span className={styles.toolOptionDesc}>
                              {tool.description}
                            </span>
                          ) : null}
                        </div>
                      );
                    }}
                    placeholder={t('plugins.apiKeys.editor.toolsPlaceholder')}
                    onChange={(values) => {
                      setSelectedTools(values);
                      setFormError(null);
                    }}
                  />
                  <div className={styles.toolQuickRow}>
                    <span className={modalStyles.sectionHint}>
                      {t('plugins.apiKeys.editor.toolsHint')}
                    </span>
                    <button
                      type="button"
                      className={styles.toolQuickAction}
                      disabled={searchToolsAllSelected}
                      onClick={handleSelectSearchTools}
                    >
                      {t('plugins.apiKeys.editor.toolSelectSearch')}
                    </button>
                  </div>
                </div>
              ) : null}
            </div>
          </section>
        </div>

        <div className={styles.ipPanel}>
          <label className={styles.fieldGroup}>
            <span className={styles.fieldLabel}>
              {t('plugins.apiKeys.editor.allowedIpsTitle')}
            </span>
            <Input.TextArea
              className={styles.textInput}
              value={allowedIpsText}
              autoSize={{ minRows: 2, maxRows: 4 }}
              placeholder={t('plugins.apiKeys.editor.allowedIpsPlaceholder')}
              aria-label={t('plugins.apiKeys.editor.allowedIps')}
              onChange={(event) => setAllowedIpsText(event.target.value)}
            />
          </label>
          <span className={modalStyles.sectionHint}>
            {t('plugins.apiKeys.editor.allowedIpsHint')}
          </span>
        </div>

        {formError ? <InlineNotice type="error" title={formError} /> : null}

        <div className={styles.editorFooter}>
          <div className={styles.footerSummary} aria-live="polite">
            <span
              className={`${styles.summaryChip} ${
                channelScope === 'none' ? styles.summaryChipOff : styles.summaryChipActive
              }`}
            >
              {t('plugins.apiKeys.editor.summaryChannel', {
                value: summaryChannelValue,
              })}
            </span>
            <span
              className={`${styles.summaryChip} ${
                toolScope === 'none' ? styles.summaryChipOff : styles.summaryChipActive
              }`}
            >
              {t('plugins.apiKeys.editor.summaryTool', { value: summaryToolValue })}
            </span>
          </div>
          <div className={modalStyles.footerActions}>
            <button
              type="button"
              className={modalStyles.actionButton}
              disabled={saving}
              onClick={onClose}
            >
              {t('common.cancel')}
            </button>
            <button
              type="button"
              className={`${modalStyles.actionButton} ${modalStyles.actionButtonPrimary}`}
              disabled={saving}
              onClick={() => void handleSave()}
            >
              <Save size={15} aria-hidden="true" />
              <span>
                {saving
                  ? t('plugins.apiKeys.editor.saving')
                  : t('plugins.apiKeys.editor.save')}
              </span>
            </button>
          </div>
        </div>
      </div>
    </Modal>
  );
};

export default ApiKeyEditorModal;
