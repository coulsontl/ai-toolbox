import React from 'react';
import { App, Dropdown, Input, Modal, Switch, Tooltip } from '@/ui';
import {
  ChevronDown,
  ChevronUp,
  Loader2,
  Plus,
  Save,
  Trash2,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  getPluginTaskNotifySettings,
  savePluginTaskNotifySettings,
  testPluginTaskNotifyChannel,
  type PluginTaskNotifyChannel,
  type PluginTaskNotifyChannelKind,
  type PluginTaskNotifyChannelPatch,
  type PluginTaskNotifyMessageFormat,
  type PluginTaskNotifySettings,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './TaskOverlays.module.less';

const MAX_CHANNELS = 30;
const URL_SUMMARY_MAX_LENGTH = 48;

const CHANNEL_KINDS: PluginTaskNotifyChannelKind[] = [
  'wecom',
  'dingtalk',
  'webhook',
  'telegram',
  'bark',
];

interface HeaderDraft {
  id: string;
  name: string;
  value: string;
}

type SecretClearKey = 'clearSecret' | 'clearBotToken' | 'clearDeviceKey';

interface ChannelDraft {
  /** Stable local key; also sent as `id` when testing an unsaved draft. */
  id: string;
  persisted: boolean;
  kind: PluginTaskNotifyChannelKind;
  name: string;
  enabled: boolean;
  url: string;
  messageFormat: PluginTaskNotifyMessageFormat;
  stripMarkdown: boolean;
  secret: string;
  clearSecret: boolean;
  hasSecret: boolean;
  headers: HeaderDraft[];
  headersDirty: boolean;
  clearHeaders: boolean;
  hasHeaders: boolean;
  headerNames: string[];
  chatId: string;
  apiBase: string;
  botToken: string;
  clearBotToken: boolean;
  hasBotToken: boolean;
  serverUrl: string;
  deviceKey: string;
  clearDeviceKey: boolean;
  hasDeviceKey: boolean;
  group: string;
  sound: string;
}

interface TestResult {
  ok: boolean;
  message: string | null;
}

interface TaskNotifyModalProps {
  open: boolean;
  onClose: () => void;
  onSaved?: (settings: PluginTaskNotifySettings) => void;
  /** Optional stacking order, e.g. when opened above another plugin modal. */
  zIndex?: number;
}

const channelDraftFromView = (channel: PluginTaskNotifyChannel): ChannelDraft => ({
  id: channel.id,
  persisted: true,
  kind: channel.kind,
  name: channel.name ?? '',
  enabled: channel.enabled,
  url: channel.url ?? '',
  messageFormat: channel.messageFormat ?? 'markdown',
  stripMarkdown: channel.stripMarkdown ?? true,
  secret: '',
  clearSecret: false,
  hasSecret: Boolean(channel.hasSecret),
  headers: (channel.headerNames ?? []).map((name, index) => ({
    id: `stored-${index}`,
    name,
    value: '',
  })),
  headersDirty: false,
  clearHeaders: false,
  hasHeaders: Boolean(channel.hasHeaders),
  headerNames: channel.headerNames ?? [],
  chatId: channel.chatId ?? '',
  apiBase: channel.apiBase ?? '',
  botToken: '',
  clearBotToken: false,
  hasBotToken: Boolean(channel.hasBotToken),
  serverUrl: channel.serverUrl ?? '',
  deviceKey: '',
  clearDeviceKey: false,
  hasDeviceKey: Boolean(channel.hasDeviceKey),
  group: channel.group ?? '',
  sound: channel.sound ?? '',
});

const createChannelDraft = (
  kind: PluginTaskNotifyChannelKind,
  id: string,
): ChannelDraft => ({
  id,
  persisted: false,
  kind,
  name: '',
  enabled: true,
  url: '',
  messageFormat: 'markdown',
  stripMarkdown: true,
  secret: '',
  clearSecret: false,
  hasSecret: false,
  headers: [],
  headersDirty: false,
  clearHeaders: false,
  hasHeaders: false,
  headerNames: [],
  chatId: '',
  apiBase: kind === 'telegram' ? 'https://api.telegram.org' : '',
  botToken: '',
  clearBotToken: false,
  hasBotToken: false,
  serverUrl: kind === 'bark' ? 'https://api.day.app' : '',
  deviceKey: '',
  clearDeviceKey: false,
  hasDeviceKey: false,
  group: '',
  sound: '',
});

const isHttpUrl = (value: string): boolean => {
  try {
    const parsed = new URL(value);
    return parsed.protocol === 'http:' || parsed.protocol === 'https:';
  } catch {
    return false;
  }
};

const summarizeUrl = (value: string): string | null => {
  const trimmed = value.trim();
  if (!trimmed) return null;
  try {
    return new URL(trimmed).host || trimmed;
  } catch {
    return trimmed.length > URL_SUMMARY_MAX_LENGTH
      ? `${trimmed.slice(0, URL_SUMMARY_MAX_LENGTH)}…`
      : trimmed;
  }
};

const collectHeaders = (headers: HeaderDraft[]): Record<string, string> => {
  const collected: Record<string, string> = {};
  for (const row of headers) {
    const name = row.name.trim();
    const value = row.value.trim();
    if (name && value) collected[name] = value;
  }
  return collected;
};

const effectiveHeaderCount = (channel: ChannelDraft): number => {
  if (channel.clearHeaders) return 0;
  if (channel.headersDirty) {
    return channel.headers.filter((row) => row.name.trim() && row.value.trim()).length;
  }
  return channel.headerNames.length;
};

const TaskNotifyModal: React.FC<TaskNotifyModalProps> = ({
  open,
  onClose,
  onSaved,
  zIndex,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const channelSeqRef = React.useRef(0);
  const headerSeqRef = React.useRef(0);
  const [desktopEnabled, setDesktopEnabled] = React.useState(true);
  const [channels, setChannels] = React.useState<ChannelDraft[]>([]);
  const [expandedIds, setExpandedIds] = React.useState<Set<string>>(new Set());
  const [collapsedHeaderIds, setCollapsedHeaderIds] = React.useState<Set<string>>(new Set());
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [saveError, setSaveError] = React.useState<string | null>(null);
  const [testingDesktop, setTestingDesktop] = React.useState(false);
  const [testingChannelId, setTestingChannelId] = React.useState<string | null>(null);
  const [testResults, setTestResults] = React.useState<Record<string, TestResult>>({});

  const loadSettings = React.useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const view = await getPluginTaskNotifySettings();
      channelSeqRef.current = 0;
      headerSeqRef.current = 0;
      setDesktopEnabled(view.desktop.enabled);
      setChannels(view.channels.map(channelDraftFromView));
      setExpandedIds(new Set());
      setCollapsedHeaderIds(new Set());
      setTestResults({});
      setSaveError(null);
    } catch (error) {
      setLoadError(formatPluginError(error));
    } finally {
      setLoading(false);
    }
  }, []);

  React.useEffect(() => {
    if (!open) return;
    setTestResults({});
    setSaveError(null);
    void loadSettings();
  }, [loadSettings, open]);

  const channelKindLabel = (kind: PluginTaskNotifyChannelKind): string => {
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
  };

  const channelSummary = (channel: ChannelDraft): string => {
    const notConfigured = t('plugins.tasks.notify.summaryNotConfigured');
    switch (channel.kind) {
      case 'wecom':
      case 'dingtalk':
        return summarizeUrl(channel.url) ?? notConfigured;
      case 'webhook': {
        const host = summarizeUrl(channel.url);
        if (!host) return notConfigured;
        const headerCount = effectiveHeaderCount(channel);
        return headerCount > 0
          ? `${host} · ${t('plugins.tasks.notify.summaryHeaders', { count: headerCount })}`
          : host;
      }
      case 'telegram': {
        const chatId = channel.chatId.trim();
        return chatId
          ? t('plugins.tasks.notify.summaryChatId', { chatId })
          : notConfigured;
      }
      case 'bark':
        return summarizeUrl(channel.serverUrl) ?? 'api.day.app';
      default:
        return notConfigured;
    }
  };

  const validateChannelDraft = (
    channel: ChannelDraft,
    includeDisabled: boolean,
  ): string | null => {
    if (!channel.enabled && !includeDisabled) return null;
    const invalidUrl = t('plugins.tasks.notify.channelUrlInvalid');
    switch (channel.kind) {
      case 'wecom': {
        const url = channel.url.trim();
        if (!url) return t('plugins.tasks.notify.wecomUrlRequired');
        return isHttpUrl(url) ? null : invalidUrl;
      }
      case 'dingtalk': {
        const url = channel.url.trim();
        if (!url) return t('plugins.tasks.notify.dingtalkUrlRequired');
        return isHttpUrl(url) ? null : invalidUrl;
      }
      case 'webhook': {
        const url = channel.url.trim();
        if (!url) return t('plugins.tasks.notify.webhookUrlRequired');
        return isHttpUrl(url) ? null : invalidUrl;
      }
      case 'telegram': {
        if (!channel.chatId.trim()) return t('plugins.tasks.notify.telegramChatRequired');
        const hasBotToken = Boolean(channel.botToken.trim())
          || (channel.hasBotToken && !channel.clearBotToken);
        if (!hasBotToken) return t('plugins.tasks.notify.telegramTokenRequired');
        const apiBase = channel.apiBase.trim();
        return apiBase && !isHttpUrl(apiBase) ? invalidUrl : null;
      }
      case 'bark': {
        const hasDeviceKey = Boolean(channel.deviceKey.trim())
          || (channel.hasDeviceKey && !channel.clearDeviceKey);
        if (!hasDeviceKey) return t('plugins.tasks.notify.barkDeviceKeyRequired');
        const serverUrl = channel.serverUrl.trim();
        return serverUrl && !isHttpUrl(serverUrl) ? invalidUrl : null;
      }
      default:
        return null;
    }
  };

  const updateChannel = (id: string, patch: Partial<ChannelDraft>) => {
    setChannels((current) => current.map((channel) => (
      channel.id === id ? { ...channel, ...patch } : channel
    )));
  };

  const updateHeader = (channelId: string, index: number, patch: Partial<HeaderDraft>) => {
    setChannels((current) => current.map((channel) => (
      channel.id === channelId
        ? {
          ...channel,
          headersDirty: true,
          clearHeaders: false,
          headers: channel.headers.map((row, rowIndex) => (
            rowIndex === index ? { ...row, ...patch } : row
          )),
        }
        : channel
    )));
  };

  const addHeader = (channelId: string) => {
    headerSeqRef.current += 1;
    const headerId = `header-${headerSeqRef.current}`;
    setChannels((current) => current.map((channel) => (
      channel.id === channelId
        ? {
          ...channel,
          headersDirty: true,
          clearHeaders: false,
          headers: [...channel.headers, { id: headerId, name: '', value: '' }],
        }
        : channel
    )));
  };

  const removeHeader = (channelId: string, index: number) => {
    setChannels((current) => current.map((channel) => (
      channel.id === channelId
        ? {
          ...channel,
          headersDirty: true,
          clearHeaders: false,
          headers: channel.headers.filter((_, rowIndex) => rowIndex !== index),
        }
        : channel
    )));
  };

  const toggleExpanded = (id: string) => {
    setExpandedIds((current) => {
      const next = new Set(current);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  };

  const toggleHeadersPanel = (id: string) => {
    setCollapsedHeaderIds((current) => {
      const next = new Set(current);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  };

  const handleAddChannel = (kind: PluginTaskNotifyChannelKind) => {
    if (saving || loading || loadError || channels.length >= MAX_CHANNELS) return;
    channelSeqRef.current += 1;
    const id = `draft-${channelSeqRef.current}`;
    setChannels((current) => [...current, createChannelDraft(kind, id)]);
    setExpandedIds((current) => new Set(current).add(id));
  };

  const handleRemoveChannel = (id: string) => {
    setChannels((current) => current.filter((channel) => channel.id !== id));
    setExpandedIds((current) => {
      const next = new Set(current);
      next.delete(id);
      return next;
    });
    setCollapsedHeaderIds((current) => {
      const next = new Set(current);
      next.delete(id);
      return next;
    });
    setTestResults((current) => {
      if (!(id in current)) return current;
      const next = { ...current };
      delete next[id];
      return next;
    });
  };

  const buildChannelPatch = (
    channel: ChannelDraft,
    includeId: boolean,
  ): PluginTaskNotifyChannelPatch => {
    const patch: PluginTaskNotifyChannelPatch = {
      ...(includeId ? { id: channel.id } : {}),
      kind: channel.kind,
      name: channel.name.trim(),
      enabled: channel.enabled,
      url: channel.url.trim(),
      chatId: channel.chatId.trim(),
      apiBase: channel.apiBase.trim(),
      serverUrl: channel.serverUrl.trim(),
      group: channel.group.trim(),
      sound: channel.sound.trim(),
    };
    if (channel.kind === 'wecom' || channel.kind === 'dingtalk') {
      patch.messageFormat = channel.messageFormat;
      patch.stripMarkdown = channel.stripMarkdown;
    }
    if (channel.kind === 'dingtalk') {
      if (channel.secret.trim()) {
        patch.secret = channel.secret.trim();
      } else if (channel.clearSecret) {
        patch.clearSecret = true;
      }
    }
    if (channel.kind === 'telegram') {
      if (channel.botToken.trim()) {
        patch.botToken = channel.botToken.trim();
      } else if (channel.clearBotToken) {
        patch.clearBotToken = true;
      }
    }
    if (channel.kind === 'bark') {
      if (channel.deviceKey.trim()) {
        patch.deviceKey = channel.deviceKey.trim();
      } else if (channel.clearDeviceKey) {
        patch.clearDeviceKey = true;
      }
    }
    if (channel.kind === 'webhook') {
      if (channel.clearHeaders) {
        patch.clearHeaders = true;
      } else if (channel.headersDirty) {
        patch.headers = collectHeaders(channel.headers);
      }
    }
    return patch;
  };

  const channelErrors = new Map(channels.map((channel) => [
    channel.id,
    validateChannelDraft(channel, false),
  ]));
  const hasChannelErrors = channels.some((channel) => Boolean(channelErrors.get(channel.id)));
  const testingAny = testingDesktop || testingChannelId !== null;
  const atChannelLimit = channels.length >= MAX_CHANNELS;
  const addDisabled = loading || Boolean(loadError) || saving || atChannelLimit;

  const handleTestDesktop = async () => {
    setTestingDesktop(true);
    try {
      const result = await testPluginTaskNotifyChannel('desktop', null, {
        desktop: { enabled: desktopEnabled },
      });
      setTestResults((current) => ({
        ...current,
        desktop: { ok: result.ok, message: result.message },
      }));
    } catch (error) {
      setTestResults((current) => ({
        ...current,
        desktop: { ok: false, message: formatPluginError(error) },
      }));
    } finally {
      setTestingDesktop(false);
    }
  };

  const handleTestChannel = async (channel: ChannelDraft) => {
    const missing = validateChannelDraft(channel, true);
    if (missing) {
      setTestResults((current) => ({
        ...current,
        [channel.id]: { ok: false, message: missing },
      }));
      return;
    }
    setTestingChannelId(channel.id);
    try {
      const result = await testPluginTaskNotifyChannel(channel.kind, channel.id, {
        channels: channels.map((item) => buildChannelPatch(item, true)),
      });
      setTestResults((current) => ({
        ...current,
        [channel.id]: { ok: result.ok, message: result.message },
      }));
    } catch (error) {
      setTestResults((current) => ({
        ...current,
        [channel.id]: { ok: false, message: formatPluginError(error) },
      }));
    } finally {
      setTestingChannelId(null);
    }
  };

  const handleSave = async () => {
    if (hasChannelErrors) {
      return;
    }
    setSaving(true);
    setSaveError(null);
    try {
      const saved = await savePluginTaskNotifySettings({
        desktop: { enabled: desktopEnabled },
        channels: channels.map((channel) => buildChannelPatch(channel, channel.persisted)),
      });
      onSaved?.(saved);
      message.success(t('plugins.tasks.notify.saveSuccess'));
      onClose();
    } catch (error) {
      setSaveError(t('plugins.tasks.notify.saveFailed', { error: formatPluginError(error) }));
    } finally {
      setSaving(false);
    }
  };

  const renderTestResult = (key: string) => {
    const result = testResults[key];
    if (!result) return null;
    return (
      <InlineNotice
        type={result.ok ? 'success' : 'error'}
        title={result.message || (result.ok
          ? t('plugins.tasks.notify.testSuccess')
          : t('plugins.tasks.notify.testFailed'))}
      />
    );
  };

  const renderFieldRow = (
    label: React.ReactNode,
    control: React.ReactNode,
  ) => (
    <div className={styles.channelFieldRow}>
      <span className={styles.channelFieldLabel}>{label}</span>
      <div className={styles.channelFieldStack}>{control}</div>
    </div>
  );

  const renderSecretActions = (
    channel: ChannelDraft,
    clearKey: SecretClearKey,
    hasSaved: boolean,
  ) => {
    if (!hasSaved && !channel[clearKey]) return null;
    const cleared = channel[clearKey];
    return (
      <div className={styles.secretRow}>
        <button
          type="button"
          className={styles.textButton}
          onClick={() => updateChannel(
            channel.id,
            { [clearKey]: !cleared } as Partial<ChannelDraft>,
          )}
        >
          {cleared
            ? t('plugins.tasks.notify.undoClearSecret')
            : t('plugins.tasks.notify.clearSecret')}
        </button>
        {cleared ? (
          <span className={styles.secretClearedHint}>
            {t('plugins.tasks.notify.secretClearedHint')}
          </span>
        ) : null}
      </div>
    );
  };

  const renderUrlRow = (channel: ChannelDraft, placeholder: string) => (
    renderFieldRow(
      t('plugins.tasks.notify.url'),
      <Input
        size="small"
        value={channel.url}
        placeholder={placeholder}
        onChange={(event) => updateChannel(channel.id, { url: event.target.value })}
      />,
    )
  );

  const renderMessageFormatRow = (channel: ChannelDraft, hint: string) => (
    <>
      {renderFieldRow(
        t('plugins.tasks.notify.messageFormat'),
        <>
          <SegmentedTabs<PluginTaskNotifyMessageFormat>
            value={channel.messageFormat}
            ariaLabel={t('plugins.tasks.notify.messageFormat')}
            options={[
              { value: 'markdown', label: t('plugins.tasks.notify.messageFormatMarkdown') },
              { value: 'text', label: t('plugins.tasks.notify.messageFormatText') },
            ]}
            onChange={(next) => updateChannel(channel.id, { messageFormat: next })}
          />
          <span className={styles.formHelper}>{hint}</span>
        </>,
      )}
      {channel.messageFormat === 'text' ? renderFieldRow(
        t('plugins.tasks.notify.stripMarkdown'),
        <>
          <span className={styles.inlineSwitchRow}>
            <Switch
              checked={channel.stripMarkdown}
              disabled={saving}
              onChange={(checked) => updateChannel(channel.id, { stripMarkdown: checked })}
            />
          </span>
          <span className={styles.formHelper}>
            {t('plugins.tasks.notify.stripMarkdownHint')}
          </span>
        </>,
      ) : null}
    </>
  );

  const renderHeadersBlock = (channel: ChannelDraft) => {
    const headerCount = effectiveHeaderCount(channel);
    const panelOpen = !collapsedHeaderIds.has(channel.id);
    return (
      <div className={styles.headersBlock}>
        <button
          type="button"
          className={styles.textButton}
          aria-expanded={panelOpen}
          onClick={() => toggleHeadersPanel(channel.id)}
        >
          {panelOpen
            ? <ChevronUp size={13} aria-hidden="true" />
            : <ChevronDown size={13} aria-hidden="true" />}
          <span>{t('plugins.tasks.notify.headersToggle', { count: headerCount })}</span>
        </button>
        {panelOpen ? (
          <div className={styles.headersEditor}>
            {channel.headers.map((row, index) => (
              <div className={styles.headerRow} key={row.id}>
                <div className={styles.headerRowInputs}>
                  <Input
                    size="small"
                    placeholder={t('plugins.tasks.notify.headerName')}
                    value={row.name}
                    onChange={(event) => updateHeader(channel.id, index, {
                      name: event.target.value,
                    })}
                  />
                  <Input.Password
                    size="small"
                    placeholder={t('plugins.tasks.notify.headerValue')}
                    value={row.value}
                    onChange={(event) => updateHeader(channel.id, index, {
                      value: event.target.value,
                    })}
                  />
                </div>
                <button
                  type="button"
                  className={styles.iconButton}
                  aria-label={t('plugins.tasks.notify.removeHeader')}
                  onClick={() => removeHeader(channel.id, index)}
                >
                  <Trash2 size={14} aria-hidden="true" />
                </button>
              </div>
            ))}
            <div className={styles.headerActions}>
              <button
                type="button"
                className={styles.textButton}
                onClick={() => addHeader(channel.id)}
              >
                <Plus size={13} aria-hidden="true" />
                <span>{t('plugins.tasks.notify.addHeader')}</span>
              </button>
              {channel.hasHeaders ? (
                <button
                  type="button"
                  className={styles.textButton}
                  onClick={() => updateChannel(channel.id, {
                    clearHeaders: !channel.clearHeaders,
                  })}
                >
                  {channel.clearHeaders
                    ? t('plugins.tasks.notify.undoClearHeaders')
                    : t('plugins.tasks.notify.clearHeaders')}
                </button>
              ) : null}
            </div>
            {channel.hasHeaders && !channel.headersDirty && !channel.clearHeaders ? (
              <span className={styles.formHelper}>
                {t('plugins.tasks.notify.headersSaved', {
                  names: channel.headerNames.join(', '),
                })}
              </span>
            ) : null}
            {channel.clearHeaders ? (
              <span className={styles.secretClearedHint}>
                {t('plugins.tasks.notify.headersClearedHint')}
              </span>
            ) : null}
            {channel.headersDirty && !channel.clearHeaders ? (
              <InlineNotice
                type="warning"
                title={t('plugins.tasks.notify.headersRewriteHint')}
              />
            ) : null}
          </div>
        ) : null}
      </div>
    );
  };

  const renderKindFields = (channel: ChannelDraft) => {
    switch (channel.kind) {
      case 'wecom':
        return (
          <>
            {renderUrlRow(
              channel,
              'https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=...',
            )}
            {renderMessageFormatRow(
              channel,
              t('plugins.tasks.notify.wecomMessageFormatHint'),
            )}
          </>
        );
      case 'dingtalk':
        return (
          <>
            {renderUrlRow(
              channel,
              'https://oapi.dingtalk.com/robot/send?access_token=...',
            )}
            {renderMessageFormatRow(
              channel,
              t('plugins.tasks.notify.dingtalkMessageFormatHint'),
            )}
            {renderFieldRow(
              t('plugins.tasks.notify.dingtalkSecret'),
              <>
                <Input.Password
                  size="small"
                  value={channel.secret}
                  placeholder={channel.hasSecret
                    ? t('plugins.tasks.notify.secretSavedPlaceholder')
                    : t('plugins.tasks.notify.dingtalkSecretPlaceholder')}
                  onChange={(event) => updateChannel(channel.id, {
                    secret: event.target.value,
                    clearSecret: event.target.value ? false : channel.clearSecret,
                  })}
                />
                {renderSecretActions(channel, 'clearSecret', channel.hasSecret)}
              </>,
            )}
          </>
        );
      case 'webhook':
        return (
          <>
            {renderFieldRow(
              t('plugins.tasks.notify.url'),
              <>
                <Input
                  size="small"
                  value={channel.url}
                  placeholder="https://hooks.example.com/..."
                  onChange={(event) => updateChannel(channel.id, {
                    url: event.target.value,
                  })}
                />
                <span className={styles.formHelper}>
                  {t('plugins.tasks.notify.webhookUnsavedHint')}
                </span>
              </>,
            )}
            {renderHeadersBlock(channel)}
          </>
        );
      case 'telegram':
        return (
          <>
            {renderFieldRow(
              t('plugins.tasks.notify.botToken'),
              <>
                <Input.Password
                  size="small"
                  value={channel.botToken}
                  placeholder={channel.hasBotToken
                    ? t('plugins.tasks.notify.secretSavedPlaceholder')
                    : '123456789:AA...'}
                  onChange={(event) => updateChannel(channel.id, {
                    botToken: event.target.value,
                    clearBotToken: event.target.value ? false : channel.clearBotToken,
                  })}
                />
                {renderSecretActions(channel, 'clearBotToken', channel.hasBotToken)}
              </>,
            )}
            {renderFieldRow(
              t('plugins.tasks.notify.chatId'),
              <Input
                size="small"
                value={channel.chatId}
                placeholder="123456789"
                onChange={(event) => updateChannel(channel.id, {
                  chatId: event.target.value,
                })}
              />,
            )}
            {renderFieldRow(
              t('plugins.tasks.notify.apiBase'),
              <Input
                size="small"
                value={channel.apiBase}
                placeholder="https://api.telegram.org"
                onChange={(event) => updateChannel(channel.id, {
                  apiBase: event.target.value,
                })}
              />,
            )}
          </>
        );
      case 'bark':
        return (
          <>
            {renderFieldRow(
              t('plugins.tasks.notify.serverUrl'),
              <Input
                size="small"
                value={channel.serverUrl}
                placeholder="https://api.day.app"
                onChange={(event) => updateChannel(channel.id, {
                  serverUrl: event.target.value,
                })}
              />,
            )}
            {renderFieldRow(
              t('plugins.tasks.notify.deviceKey'),
              <>
                <Input.Password
                  size="small"
                  value={channel.deviceKey}
                  placeholder={channel.hasDeviceKey
                    ? t('plugins.tasks.notify.secretSavedPlaceholder')
                    : t('plugins.tasks.notify.deviceKeyPlaceholder')}
                  onChange={(event) => updateChannel(channel.id, {
                    deviceKey: event.target.value,
                    clearDeviceKey: event.target.value ? false : channel.clearDeviceKey,
                  })}
                />
                {renderSecretActions(channel, 'clearDeviceKey', channel.hasDeviceKey)}
              </>,
            )}
            <div className={styles.channelFieldSplit}>
              <div className={styles.channelFieldRow}>
                <span className={styles.channelFieldLabel}>
                  {t('plugins.tasks.notify.group')}
                </span>
                <div className={styles.channelFieldStack}>
                  <Input
                    size="small"
                    value={channel.group}
                    placeholder={t('plugins.tasks.notify.groupPlaceholder')}
                    onChange={(event) => updateChannel(channel.id, {
                      group: event.target.value,
                    })}
                  />
                </div>
              </div>
              <div className={styles.channelFieldRow}>
                <span className={styles.channelFieldLabel}>
                  {t('plugins.tasks.notify.sound')}
                </span>
                <div className={styles.channelFieldStack}>
                  <Input
                    size="small"
                    value={channel.sound}
                    placeholder={t('plugins.tasks.notify.soundPlaceholder')}
                    onChange={(event) => updateChannel(channel.id, {
                      sound: event.target.value,
                    })}
                  />
                </div>
              </div>
            </div>
          </>
        );
      default:
        return null;
    }
  };

  const renderChannel = (channel: ChannelDraft) => {
    const expanded = expandedIds.has(channel.id);
    const error = channelErrors.get(channel.id) ?? null;
    const testing = testingChannelId === channel.id;
    const busy = saving || testingAny;
    const summary = channelSummary(channel);
    const rawSummary = channel.kind === 'telegram'
      ? channel.chatId.trim()
      : channel.kind === 'bark'
        ? channel.serverUrl.trim()
        : channel.url.trim();
    return (
      <div
        key={channel.id}
        className={`${styles.channelItem} ${expanded ? styles.channelItemExpanded : ''}`}
      >
        <div className={styles.channelHead}>
          <span className={styles.kindPill}>{channelKindLabel(channel.kind)}</span>
          {channel.name.trim() ? (
            <span className={styles.channelName} title={channel.name}>
              {channel.name}
            </span>
          ) : null}
          <span
            className={styles.channelSummary}
            title={rawSummary || summary}
          >
            {summary}
          </span>
          <div className={styles.channelActions}>
            <button
              type="button"
              className={styles.textButton}
              disabled={busy}
              onClick={() => void handleTestChannel(channel)}
            >
              {testing ? (
                <Loader2 size={13} className={styles.spin} aria-hidden="true" />
              ) : null}
              <span>{testing
                ? t('plugins.tasks.notify.testingShort')
                : t('plugins.tasks.notify.testShort')}</span>
            </button>
            <Tooltip title={expanded
              ? t('plugins.tasks.notify.collapse')
              : t('plugins.tasks.notify.expand')}
            >
              <button
                type="button"
                className={styles.iconButton}
                aria-label={expanded
                  ? t('plugins.tasks.notify.collapse')
                  : t('plugins.tasks.notify.expand')}
                aria-expanded={expanded}
                onClick={() => toggleExpanded(channel.id)}
              >
                {expanded
                  ? <ChevronUp size={14} aria-hidden="true" />
                  : <ChevronDown size={14} aria-hidden="true" />}
              </button>
            </Tooltip>
            <Switch
              checked={channel.enabled}
              disabled={saving}
              onChange={(checked) => updateChannel(channel.id, { enabled: checked })}
            />
            <Tooltip title={t('plugins.tasks.notify.removeChannel')}>
              <button
                type="button"
                className={styles.iconButton}
                aria-label={t('plugins.tasks.notify.removeChannel')}
                disabled={saving}
                onClick={() => handleRemoveChannel(channel.id)}
              >
                <Trash2 size={14} aria-hidden="true" />
              </button>
            </Tooltip>
          </div>
        </div>
        {error ? (
          <div className={styles.channelNotice}>
            <InlineNotice type="warning" title={error} />
          </div>
        ) : null}
        {expanded ? (
          <div className={styles.channelBody}>
            {renderFieldRow(
              t('plugins.tasks.notify.name'),
              <Input
                size="small"
                value={channel.name}
                placeholder={t('plugins.tasks.notify.namePlaceholder')}
                onChange={(event) => updateChannel(channel.id, {
                  name: event.target.value,
                })}
              />,
            )}
            {renderKindFields(channel)}
          </div>
        ) : null}
        {testResults[channel.id] ? (
          <div className={styles.channelTestResult}>
            {renderTestResult(channel.id)}
          </div>
        ) : null}
      </div>
    );
  };

  return (
    <Modal
      open={open}
      onCancel={onClose}
      zIndex={zIndex}
      rootClassName={`${styles.modalRoot} ${styles.notifyModal}`}
      title={t('plugins.tasks.notify.title')}
      closable={!saving}
      mask={{ closable: !saving }}
      footer={(
        <div className={styles.footerActions}>
          <button type="button" className={styles.actionButton} onClick={onClose} disabled={saving}>
            <X size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.notify.cancel')}</span>
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={() => void handleSave()}
            disabled={saving || loading || Boolean(loadError) || hasChannelErrors}
          >
            <Save size={14} aria-hidden="true" />
            <span>{saving
              ? t('plugins.tasks.notify.saving')
              : t('plugins.tasks.notify.save')}</span>
          </button>
        </div>
      )}
    >
      <div className={styles.notifyBody}>
        {loading ? (
          <div className={styles.loadingState}>
            <Loader2 size={16} className={styles.spin} aria-hidden="true" />
            <span>{t('plugins.tasks.notify.loading')}</span>
          </div>
        ) : null}
        {loadError ? (
          <InlineNotice
            type="error"
            title={t('plugins.tasks.notify.loadFailed', { error: loadError })}
            action={(
              <button
                type="button"
                className={styles.textButton}
                onClick={() => void loadSettings()}
              >
                {t('plugins.tasks.notify.retry')}
              </button>
            )}
          />
        ) : null}
        {saveError ? <InlineNotice type="error" title={saveError} /> : null}
        {!loading && !loadError ? (
          <>
            {hasChannelErrors ? (
              <InlineNotice
                type="warning"
                title={t('plugins.tasks.notify.fixRequired')}
              />
            ) : null}

            <section className={styles.desktopBar}>
              <div className={styles.desktopBarMain}>
                <h3 className={styles.desktopBarTitle}>
                  {t('plugins.tasks.notify.desktopTitle')}
                </h3>
                <p className={styles.desktopBarDescription}>
                  {t('plugins.tasks.notify.desktopDescription')}
                </p>
              </div>
              <div className={styles.desktopBarActions}>
                <button
                  type="button"
                  className={styles.actionButton}
                  disabled={saving || testingAny}
                  onClick={() => void handleTestDesktop()}
                >
                  {testingDesktop ? (
                    <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                  ) : null}
                  <span>{testingDesktop
                    ? t('plugins.tasks.notify.testing')
                    : t('plugins.tasks.notify.test')}</span>
                </button>
                <Switch
                  checked={desktopEnabled}
                  disabled={saving}
                  onChange={setDesktopEnabled}
                />
              </div>
            </section>
            {renderTestResult('desktop')}

            <section className={styles.channelsSection}>
              <div className={styles.channelsHeader}>
                <div className={styles.channelsHeading}>
                  <h3 className={styles.sectionTitle}>
                    {t('plugins.tasks.notify.channelTitle', {
                      count: channels.length,
                    })}
                  </h3>
                  {atChannelLimit ? (
                    <span className={styles.channelsLimit}>
                      {t('plugins.tasks.notify.channelLimit')}
                    </span>
                  ) : null}
                </div>
                <Dropdown
                  trigger={['click']}
                  disabled={addDisabled}
                  menu={{
                    items: CHANNEL_KINDS.map((kind) => ({
                      key: kind,
                      label: channelKindLabel(kind),
                    })),
                    onClick: ({ key }) => handleAddChannel(
                      key as PluginTaskNotifyChannelKind,
                    ),
                  }}
                >
                  <button
                    type="button"
                    className={styles.actionButton}
                    disabled={addDisabled}
                  >
                    <Plus size={14} aria-hidden="true" />
                    <span>{t('plugins.tasks.notify.addChannel')}</span>
                  </button>
                </Dropdown>
              </div>

              {channels.length === 0 ? (
                <div className={styles.channelEmpty}>
                  <div className={styles.channelEmptyTitle}>
                    {t('plugins.tasks.notify.channelEmptyTitle')}
                  </div>
                  <div className={styles.channelEmptyDescription}>
                    {t('plugins.tasks.notify.channelEmptyDescription')}
                  </div>
                  <div className={styles.quickAdd}>
                    {CHANNEL_KINDS.map((kind) => (
                      <button
                        type="button"
                        className={styles.quickAddButton}
                        disabled={addDisabled}
                        key={kind}
                        onClick={() => handleAddChannel(kind)}
                      >
                        <Plus size={12} aria-hidden="true" />
                        <span>{channelKindLabel(kind)}</span>
                      </button>
                    ))}
                  </div>
                </div>
              ) : (
                <div className={styles.channelList}>
                  {channels.map(renderChannel)}
                </div>
              )}
            </section>
          </>
        ) : null}
      </div>
    </Modal>
  );
};

export default TaskNotifyModal;
