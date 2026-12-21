import React from 'react';
import { App, Dropdown, Input, Modal, Select, Switch, Tooltip, type MenuProps } from 'antd';
import {
  Check,
  ChevronDown,
  ListPlus,
  Pencil,
  Plus,
  Radar,
  Trash2,
  X,
} from 'lucide-react';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import {
  detectCustomChannelEndpoints,
  updateCustomChannel,
  type CustomChannelEndpointDetectReason,
  type CustomChannelEndpointOverride,
  type CustomChannelModelProtocol,
  type CustomChannelProtocol,
  type CustomChannelView,
  type DetectedCustomChannelEndpoint,
} from '@/services';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import InlineNotice from '@/components/common/InlineNotice';
import {
  EndpointProtocolBadge,
  endpointProtocolGroupLabel,
  endpointProtocolLabel,
} from './EndpointProtocolBadges';
import {
  applyEndpointPreset,
  CUSTOM_CHANNEL_CHAT_PROTOCOLS,
  CUSTOM_CHANNEL_ENDPOINT_PRESETS,
  CUSTOM_CHANNEL_PROTOCOLS,
  defaultEndpointPathForProtocol,
  findBlockingModelProtocolsForEndpointRemoval,
  groupCustomChannelProtocols,
  mergeDetectedChannelEndpoints,
  resolveCustomChannelSupportedProtocols,
  validateCustomChannelEndpointOverride,
  validateCustomChannelModelProtocol,
  type CustomChannelEndpointPreset,
  type CustomChannelEndpointPresetId,
  type CustomChannelEndpointValidationIssue,
  type CustomChannelModelProtocolValidationIssue,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

interface CustomChannelEndpointsModalProps {
  open: boolean;
  channel: CustomChannelView | null;
  onClose: () => void;
  onSaved: (channel: CustomChannelView) => void;
}

interface GroupedProtocolOption {
  label: string;
  options: Array<{ value: CustomChannelProtocol; label: string }>;
}

function buildGroupedProtocolOptions(
  protocols: readonly CustomChannelProtocol[],
  t: TFunction,
): GroupedProtocolOption[] {
  return groupCustomChannelProtocols(protocols).map((group) => ({
    label: endpointProtocolGroupLabel(t, group.id),
    options: group.protocols.map((protocol) => ({
      value: protocol,
      label: endpointProtocolLabel(t, protocol),
    })),
  }));
}

function endpointPresetLabel(t: TFunction, presetId: CustomChannelEndpointPresetId): string {
  switch (presetId) {
    case 'openai-multimodal':
      return t('plugins.accounts.custom.endpointsModal.preset.openaiMultimodal');
    case 'openai-rag':
      return t('plugins.accounts.custom.endpointsModal.preset.openaiRag');
    case 'jina-suite':
      return t('plugins.accounts.custom.endpointsModal.preset.jinaSuite');
    case 'jev-decision':
      return t('plugins.accounts.custom.endpointsModal.preset.jevDecision');
    case 'seedance-video':
      return t('plugins.accounts.custom.endpointsModal.preset.seedanceVideo');
    default:
      return presetId;
  }
}

interface BlockedEndpointRemoval {
  protocol: CustomChannelProtocol;
  models: string[];
}

/**
 * Per-protocol base URL / path overrides plus per-model protocol allowlists.
 *
 * Both halves are committed together because each validates against the other:
 * deleting an endpoint that an enabled model protocol still references is
 * rejected, so they cannot be saved in two separate requests.
 */
const CustomChannelEndpointsModal: React.FC<CustomChannelEndpointsModalProps> = ({
  open,
  channel,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const lastInitRef = React.useRef<string | null>(null);
  const [endpoints, setEndpoints] = React.useState<CustomChannelEndpointOverride[]>([]);
  const [modelProtocols, setModelProtocols] = React.useState<CustomChannelModelProtocol[]>([]);
  const [detectionResults, setDetectionResults] = React.useState<
    DetectedCustomChannelEndpoint[] | null
  >(null);
  const [detecting, setDetecting] = React.useState(false);
  const [blockedRemoval, setBlockedRemoval] = React.useState<BlockedEndpointRemoval | null>(null);
  const [addProtocol, setAddProtocol] = React.useState<CustomChannelProtocol | undefined>();
  const [addBaseUrl, setAddBaseUrl] = React.useState('');
  const [addPath, setAddPath] = React.useState('');
  const [addError, setAddError] = React.useState<string | null>(null);
  const [editingEndpointProtocol, setEditingEndpointProtocol] =
    React.useState<CustomChannelProtocol | null>(null);
  const [modelDraft, setModelDraft] = React.useState('');
  const [protocolDraft, setProtocolDraft] = React.useState<CustomChannelProtocol[]>([]);
  const [editingModel, setEditingModel] = React.useState<string | null>(null);
  const [modelError, setModelError] = React.useState<string | null>(null);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    if (!channel || lastInitRef.current === channel.id) {
      return;
    }
    lastInitRef.current = channel.id;
    setEndpoints((channel.endpoints ?? []).map((endpoint) => ({ ...endpoint })));
    setModelProtocols((channel.modelProtocols ?? []).map((entry) => ({
      ...entry,
      protocols: [...entry.protocols],
    })));
    setDetectionResults(null);
    setDetecting(false);
    setBlockedRemoval(null);
    setAddProtocol(undefined);
    setAddBaseUrl('');
    setAddPath('');
    setAddError(null);
    setEditingEndpointProtocol(null);
    setModelDraft('');
    setProtocolDraft([]);
    setEditingModel(null);
    setModelError(null);
    setFormError(null);
    setSaving(false);
  }, [channel, open]);

  const effectiveProtocols = React.useMemo(() => (
    channel
      ? resolveCustomChannelSupportedProtocols({
        protocol: channel.protocol,
        endpoints,
      })
      : []
  ), [channel, endpoints]);

  // An endpoint removal must drop any unsaved protocol selection that no longer
  // exists, otherwise the multi-select would keep a value it cannot offer.
  React.useEffect(() => {
    setProtocolDraft((current) => {
      const next = current.filter((protocol) => effectiveProtocols.includes(protocol));
      return next.length === current.length ? current : next;
    });
  }, [effectiveProtocols]);

  const availableAddProtocols = React.useMemo(
    () => CUSTOM_CHANNEL_PROTOCOLS.filter(
      (protocol) => protocol === editingEndpointProtocol
        || !endpoints.some((endpoint) => endpoint.protocol === protocol),
    ),
    [editingEndpointProtocol, endpoints],
  );

  const orderedDetectionResults = React.useMemo(() => {
    if (!detectionResults) {
      return null;
    }
    return CUSTOM_CHANNEL_CHAT_PROTOCOLS
      .map((protocol) => detectionResults.find((entry) => entry.protocol === protocol))
      .filter((entry): entry is DetectedCustomChannelEndpoint => Boolean(entry));
  }, [detectionResults]);

  const modelOptions = React.useMemo(
    () => (channel?.models ?? []).map((model) => ({ value: model.id })),
    [channel?.models],
  );

  const modelProtocolOptions = React.useMemo(
    () => buildGroupedProtocolOptions(effectiveProtocols, t),
    [effectiveProtocols, t],
  );

  const addProtocolOptions = React.useMemo(
    () => buildGroupedProtocolOptions(availableAddProtocols, t),
    [availableAddProtocols, t],
  );

  const quickAddMenuItems = React.useMemo<MenuProps['items']>(() => {
    const configured = new Set(endpoints.map((endpoint) => endpoint.protocol));
    return CUSTOM_CHANNEL_ENDPOINT_PRESETS.map((preset) => {
      const missingCount = preset.protocols.filter(
        (protocol) => !configured.has(protocol),
      ).length;
      return {
        key: preset.id,
        disabled: saving || missingCount === 0,
        label: (
          <span className={styles.presetMenuItem}>
            <span>{endpointPresetLabel(t, preset.id)}</span>
            <span className={styles.presetMenuItemMeta}>
              {missingCount > 0
                ? t('plugins.accounts.custom.endpointsModal.presetMissingCount', {
                  count: missingCount,
                })
                : t('plugins.accounts.custom.endpointsModal.presetAllConfigured')}
            </span>
          </span>
        ),
      };
    });
  }, [endpoints, saving, t]);

  const pathPlaceholder = addProtocol
    ? t('plugins.accounts.custom.endpointsModal.addPathDefaultPlaceholder', {
      path: defaultEndpointPathForProtocol(addProtocol),
    })
    : t('plugins.accounts.custom.endpointsModal.addPathPlaceholder');
  const selectedDefaultPath = addProtocol
    ? defaultEndpointPathForProtocol(addProtocol)
    : '';

  const trimmedModelDraft = modelDraft.trim();
  const duplicateModelHint = trimmedModelDraft
    && modelProtocols.some(
      (entry) => entry.model === trimmedModelDraft && entry.model !== editingModel,
    )
    ? trimmedModelDraft
    : null;

  const endpointIssueLabel = (
    issue: CustomChannelEndpointValidationIssue,
    protocol: CustomChannelProtocol | undefined,
  ): string => {
    switch (issue) {
      case 'protocolRequired':
        return t('plugins.accounts.custom.endpointsModal.endpointProtocolRequired');
      case 'duplicateProtocol':
        return t('plugins.accounts.custom.endpointsModal.endpointDuplicate', {
          protocol: protocol ? endpointProtocolLabel(t, protocol) : '',
        });
      case 'invalidBaseUrl':
        return t('plugins.accounts.custom.endpointsModal.endpointInvalidBaseUrl');
      case 'invalidPath':
        return t('plugins.accounts.custom.endpointsModal.endpointInvalidPath');
      default:
        return '';
    }
  };

  const modelIssueLabel = (
    issue: CustomChannelModelProtocolValidationIssue,
  ): string => {
    switch (issue) {
      case 'modelRequired':
        return t('plugins.accounts.custom.endpointsModal.modelRequired');
      case 'duplicateModel':
        return t('plugins.accounts.custom.endpointsModal.duplicateModel', {
          model: trimmedModelDraft,
        });
      case 'protocolsRequired':
        return t('plugins.accounts.custom.endpointsModal.protocolsRequired');
      case 'protocolUnavailable': {
        const unavailable = protocolDraft.find(
          (protocol) => !effectiveProtocols.includes(protocol),
        );
        return t('plugins.accounts.custom.endpointsModal.protocolUnavailable', {
          protocol: unavailable ? endpointProtocolLabel(t, unavailable) : '',
        });
      }
      default:
        return '';
    }
  };

  const detectionReasonLabel = (
    reason: CustomChannelEndpointDetectReason,
  ): string => {
    switch (reason) {
      case 'supported':
        return t('plugins.accounts.custom.endpointsModal.detectReasonSupported');
      case 'not_found':
        return t('plugins.accounts.custom.endpointsModal.detectReasonNotFound');
      case 'auth_error':
        return t('plugins.accounts.custom.endpointsModal.detectReasonAuthError');
      case 'rate_limited':
        return t('plugins.accounts.custom.endpointsModal.detectReasonRateLimited');
      case 'server_error':
        return t('plugins.accounts.custom.endpointsModal.detectReasonServerError');
      case 'unreachable':
        return t('plugins.accounts.custom.endpointsModal.detectReasonUnreachable');
      case 'invalid_request':
        return t('plugins.accounts.custom.endpointsModal.detectReasonInvalidRequest');
      default:
        return reason;
    }
  };

  const resetEndpointDraft = () => {
    setAddProtocol(undefined);
    setAddBaseUrl('');
    setAddPath('');
    setAddError(null);
    setEditingEndpointProtocol(null);
  };

  const resetModelEditor = () => {
    setModelDraft('');
    setProtocolDraft([]);
    setEditingModel(null);
    setModelError(null);
  };

  const handleSubmitEndpoint = () => {
    if (!addProtocol) {
      setAddError(t('plugins.accounts.custom.endpointsModal.endpointProtocolRequired'));
      return;
    }
    const issue = validateCustomChannelEndpointOverride(
      endpoints,
      {
        protocol: addProtocol,
        baseUrl: addBaseUrl,
        path: addPath,
      },
      editingEndpointProtocol,
    );
    if (issue) {
      setAddError(endpointIssueLabel(issue, addProtocol));
      return;
    }
    const nextEndpoint: CustomChannelEndpointOverride = {
      protocol: addProtocol,
      baseUrl: addBaseUrl.trim(),
      path: addPath.trim(),
    };
    if (editingEndpointProtocol) {
      setEndpoints((current) => current.map((endpoint) => (
        endpoint.protocol === editingEndpointProtocol ? nextEndpoint : endpoint
      )));
    } else {
      setEndpoints((current) => [...current, nextEndpoint]);
    }
    resetEndpointDraft();
    setBlockedRemoval(null);
  };

  const handleStartEditEndpoint = (endpoint: CustomChannelEndpointOverride) => {
    setEditingEndpointProtocol(endpoint.protocol);
    setAddProtocol(endpoint.protocol);
    setAddBaseUrl(endpoint.baseUrl);
    setAddPath(endpoint.path);
    setAddError(null);
    setBlockedRemoval(null);
  };

  const handleApplyEndpointPreset = (preset: CustomChannelEndpointPreset) => {
    const configured = new Set(endpoints.map((endpoint) => endpoint.protocol));
    const missingCount = preset.protocols.filter(
      (protocol) => !configured.has(protocol),
    ).length;
    if (missingCount === 0) {
      return;
    }
    setEndpoints((current) => applyEndpointPreset(current, preset.protocols));
    setBlockedRemoval(null);
    setAddError(null);
    message.success(t('plugins.accounts.custom.endpointsModal.presetAdded', {
      count: missingCount,
    }));
  };

  const handleRemoveEndpoint = (endpoint: CustomChannelEndpointOverride) => {
    if (!channel) {
      return;
    }
    const blockingModels = findBlockingModelProtocolsForEndpointRemoval(
      channel.protocol,
      modelProtocols,
      endpoint.protocol,
    );
    if (blockingModels.length > 0) {
      setBlockedRemoval({ protocol: endpoint.protocol, models: blockingModels });
      return;
    }
    setEndpoints((current) => current.filter(
      (entry) => entry.protocol !== endpoint.protocol,
    ));
    if (editingEndpointProtocol === endpoint.protocol) {
      resetEndpointDraft();
    }
    setBlockedRemoval(null);
    setAddError(null);
  };

  const handleDetectEndpoints = async () => {
    if (!channel) {
      return;
    }
    setDetecting(true);
    setFormError(null);
    try {
      const result = await detectCustomChannelEndpoints({ id: channel.id });
      setDetectionResults(result.endpoints);
      setEndpoints((current) => mergeDetectedChannelEndpoints(
        channel.protocol,
        current,
        result.endpoints,
      ));
      setBlockedRemoval(null);
    } catch (error) {
      setFormError(t('plugins.accounts.custom.endpointsModal.detectFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setDetecting(false);
    }
  };

  const handleAddModelProtocol = () => {
    const issue = validateCustomChannelModelProtocol(
      modelProtocols,
      effectiveProtocols,
      { model: modelDraft, protocols: protocolDraft },
      editingModel,
    );
    if (issue) {
      setModelError(modelIssueLabel(issue));
      return;
    }
    const model = modelDraft.trim();
    if (editingModel) {
      setModelProtocols((current) => current.map((entry) => (
        entry.model === editingModel
          ? { ...entry, model, protocols: [...protocolDraft] }
          : entry
      )));
    } else {
      setModelProtocols((current) => [
        ...current,
        { model, protocols: [...protocolDraft], enabled: true },
      ]);
    }
    setBlockedRemoval(null);
    resetModelEditor();
  };

  const handleStartEditModelProtocol = (entry: CustomChannelModelProtocol) => {
    setEditingModel(entry.model);
    setModelDraft(entry.model);
    setProtocolDraft([...entry.protocols]);
    setModelError(null);
  };

  const handleRemoveModelProtocol = (model: string) => {
    setModelProtocols((current) => current.filter((entry) => entry.model !== model));
    setBlockedRemoval(null);
    if (editingModel === model) {
      resetModelEditor();
    }
  };

  const handleToggleModelProtocol = (model: string, enabled: boolean) => {
    setModelProtocols((current) => current.map((entry) => (
      entry.model === model ? { ...entry, enabled } : entry
    )));
    setBlockedRemoval(null);
  };

  const handleSave = async () => {
    if (!channel) {
      return;
    }
    const unavailableEntry = modelProtocols.find((entry) => (
      entry.enabled
      && entry.protocols.some((protocol) => !effectiveProtocols.includes(protocol))
    ));
    if (unavailableEntry) {
      const unavailable = unavailableEntry.protocols.find(
        (protocol) => !effectiveProtocols.includes(protocol),
      );
      setFormError(t('plugins.accounts.custom.endpointsModal.modelProtocolUnavailable', {
        model: unavailableEntry.model,
        protocol: unavailable ? endpointProtocolLabel(t, unavailable) : '',
      }));
      return;
    }

    setSaving(true);
    setFormError(null);
    try {
      const saved = await updateCustomChannel({
        id: channel.id,
        endpoints: endpoints.map((endpoint) => ({
          protocol: endpoint.protocol,
          baseUrl: endpoint.baseUrl.trim(),
          path: endpoint.path.trim(),
        })),
        modelProtocols: modelProtocols.map((entry) => ({
          model: entry.model.trim(),
          protocols: [...entry.protocols],
          enabled: entry.enabled,
        })),
      });
      onSaved(saved);
      message.success(t('plugins.accounts.custom.endpointsModal.saved'));
      onClose();
    } catch (error) {
      setFormError(t('plugins.accounts.custom.endpointsModal.saveFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open && Boolean(channel)}
      title={channel
        ? t('plugins.accounts.custom.endpointsModal.title', { name: channel.name })
        : ''}
      width="min(820px, 92vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        {channel ? (
          <>
            <div className={styles.sectionCard}>
              <div className={styles.sectionHeaderRow}>
                <div className={styles.sectionTitleGroup}>
                  <h3 className={styles.modalSectionTitle}>
                    {t('plugins.accounts.custom.endpointsModal.defaultSectionTitle')}
                  </h3>
                  <p className={styles.sectionHint}>
                    {t('plugins.accounts.custom.endpointsModal.defaultSectionHint')}
                  </p>
                </div>
              </div>
              <div className={styles.defaultEndpointCard}>
                <span className={styles.endpointIdentity}>
                  <EndpointProtocolBadge protocol={channel.protocol} />
                  <span className={styles.endpointProtocolName}>
                    {endpointProtocolLabel(t, channel.protocol)}
                  </span>
                  <span className={styles.primaryTag}>
                    {t('plugins.accounts.custom.endpointsModal.primaryTag')}
                  </span>
                </span>
                <div className={styles.defaultEndpointRows}>
                  <div className={styles.defaultEndpointRow}>
                    <span className={styles.endpointValueLabel}>
                      {t('plugins.accounts.custom.endpointsModal.baseUrlField')}
                    </span>
                    <code className={styles.endpointValueText}>
                      {channel.baseUrl || '—'}
                    </code>
                  </div>
                  <div className={styles.defaultEndpointRow}>
                    <span className={styles.endpointValueLabel}>
                      {t('plugins.accounts.custom.endpointsModal.pathField')}
                    </span>
                    <code className={styles.endpointValueText}>
                      {defaultEndpointPathForProtocol(channel.protocol)}
                    </code>
                  </div>
                </div>
              </div>
            </div>

            <div className={styles.sectionCard}>
              <div className={styles.sectionHeaderRow}>
                <div className={styles.sectionTitleGroup}>
                  <h3 className={styles.modalSectionTitle}>
                    {t('plugins.accounts.custom.endpointsModal.customSectionTitle')}
                  </h3>
                  <p className={styles.sectionHint}>
                    {t('plugins.accounts.custom.endpointsModal.customSectionHint')}
                  </p>
                </div>
                <div className={styles.sectionHeaderActions}>
                  <Dropdown
                    trigger={['click']}
                    placement="bottomRight"
                    menu={{
                      items: quickAddMenuItems,
                      onClick: ({ key }) => {
                        const preset = CUSTOM_CHANNEL_ENDPOINT_PRESETS.find(
                          (entry) => entry.id === key,
                        );
                        if (preset) {
                          handleApplyEndpointPreset(preset);
                        }
                      },
                    }}
                  >
                    <button
                      type="button"
                      className={styles.toolButton}
                      title={t('plugins.accounts.custom.endpointsModal.quickAddHint')}
                      disabled={saving}
                    >
                      <ListPlus size={14} aria-hidden="true" />
                      <span>{t('plugins.accounts.custom.endpointsModal.quickAdd')}</span>
                      <ChevronDown size={13} aria-hidden="true" />
                    </button>
                  </Dropdown>
                  <button
                    type="button"
                    className={styles.toolButton}
                    disabled={detecting || saving}
                    onClick={() => void handleDetectEndpoints()}
                  >
                    <Radar
                      size={14}
                      className={detecting ? styles.spinningIcon : undefined}
                      aria-hidden="true"
                    />
                    <span>
                      {detecting
                        ? t('plugins.accounts.custom.endpointsModal.detecting')
                        : t('plugins.accounts.custom.endpointsModal.detect')}
                    </span>
                  </button>
                </div>
              </div>

              {orderedDetectionResults ? (
                <div className={styles.detectGrid}>
                  {orderedDetectionResults.map((result) => (
                    <div
                      key={result.protocol}
                      className={`${styles.detectCard} ${
                        result.supported ? styles.detectCardSupported : ''
                      }`}
                    >
                      <EndpointProtocolBadge protocol={result.protocol} />
                      <span className={styles.detectBody}>
                        <span className={styles.detectName}>
                          {endpointProtocolLabel(t, result.protocol)}
                        </span>
                        <span className={styles.detectReason}>
                          {detectionReasonLabel(result.reason)}
                          {result.statusCode > 0 ? ` · ${result.statusCode}` : ''}
                        </span>
                      </span>
                    </div>
                  ))}
                </div>
              ) : null}

              {endpoints.length === 0 ? (
                <div className={styles.inlineEmpty}>
                  {t('plugins.accounts.custom.endpointsModal.endpointEmpty')}
                </div>
              ) : (
                <div className={styles.endpointList}>
                  {endpoints.map((endpoint) => {
                    const baseUrl = endpoint.baseUrl.trim();
                    const path = endpoint.path.trim();
                    const isEditing = editingEndpointProtocol === endpoint.protocol;
                    const protocolLabel = endpointProtocolLabel(t, endpoint.protocol);
                    return (
                      <div
                        key={endpoint.protocol}
                        className={`${styles.endpointRow} ${
                          isEditing ? styles.endpointRowEditing : ''
                        }`}
                      >
                        <span className={styles.endpointIdentity}>
                          <EndpointProtocolBadge protocol={endpoint.protocol} />
                          <span className={styles.endpointProtocolName}>
                            {protocolLabel}
                          </span>
                          {isEditing ? (
                            <span className={styles.editingTag}>
                              {t('plugins.accounts.custom.endpointsModal.editingTag')}
                            </span>
                          ) : null}
                        </span>
                        <span className={styles.endpointValues}>
                          <span className={styles.endpointValueLine}>
                            <span className={styles.endpointValueLabel}>
                              {t('plugins.accounts.custom.endpointsModal.baseUrlField')}
                            </span>
                            <code
                              className={baseUrl
                                ? styles.endpointValueText
                                : styles.endpointInherited}
                            >
                              {baseUrl
                                || t('plugins.accounts.custom.endpointsModal.inheritBaseUrl')}
                            </code>
                          </span>
                          <span className={styles.endpointValueLine}>
                            <span className={styles.endpointValueLabel}>
                              {t('plugins.accounts.custom.endpointsModal.pathField')}
                            </span>
                            <code
                              className={path
                                ? styles.endpointValueText
                                : styles.endpointInherited}
                            >
                              {path
                                || t('plugins.accounts.custom.endpointsModal.inheritPath')}
                            </code>
                          </span>
                        </span>
                        <span className={styles.endpointRowActions}>
                          <Tooltip
                            title={t('plugins.accounts.custom.endpointsModal.editEndpoint', {
                              protocol: protocolLabel,
                            })}
                          >
                            <button
                              type="button"
                              className={styles.rowIconButton}
                              aria-label={t(
                                'plugins.accounts.custom.endpointsModal.editEndpoint',
                                { protocol: protocolLabel },
                              )}
                              disabled={saving}
                              onClick={() => handleStartEditEndpoint(endpoint)}
                            >
                              <Pencil size={14} aria-hidden="true" />
                            </button>
                          </Tooltip>
                          <Tooltip
                            title={t('plugins.accounts.custom.endpointsModal.removeEndpoint', {
                              protocol: protocolLabel,
                            })}
                          >
                            <button
                              type="button"
                              className={`${styles.rowIconButton} ${styles.rowIconButtonDanger}`}
                              aria-label={t(
                                'plugins.accounts.custom.endpointsModal.removeEndpoint',
                                { protocol: protocolLabel },
                              )}
                              disabled={saving}
                              onClick={() => handleRemoveEndpoint(endpoint)}
                            >
                              <Trash2 size={14} aria-hidden="true" />
                            </button>
                          </Tooltip>
                        </span>
                      </div>
                    );
                  })}
                </div>
              )}

              {blockedRemoval ? (
                <InlineNotice
                  type="warning"
                  title={t(
                    'plugins.accounts.custom.endpointsModal.endpointRemovalBlockedTitle',
                    { protocol: endpointProtocolLabel(t, blockedRemoval.protocol) },
                  )}
                  description={t(
                    'plugins.accounts.custom.endpointsModal.endpointRemovalBlockedDesc',
                    { models: blockedRemoval.models.join(', ') },
                  )}
                  closable
                  onClose={() => setBlockedRemoval(null)}
                />
              ) : null}

              <div className={styles.endpointAddRow}>
                <Select
                  value={addProtocol}
                  onChange={(value: CustomChannelProtocol) => {
                    setAddProtocol(value);
                    setAddError(null);
                  }}
                  options={addProtocolOptions}
                  placeholder={t('plugins.accounts.custom.endpointsModal.addProtocolPlaceholder')}
                  aria-label={t('plugins.accounts.custom.endpointsModal.addProtocol')}
                  className={styles.endpointProtocolSelect}
                  popupMatchSelectWidth={false}
                  disabled={
                    saving
                    || Boolean(editingEndpointProtocol)
                    || availableAddProtocols.length === 0
                  }
                />
                <Input
                  value={addBaseUrl}
                  onChange={(event) => {
                    setAddBaseUrl(event.target.value);
                    setAddError(null);
                  }}
                  onPressEnter={handleSubmitEndpoint}
                  placeholder={t('plugins.accounts.custom.endpointsModal.addBaseUrlPlaceholder')}
                  aria-label={t('plugins.accounts.custom.endpointsModal.addBaseUrlPlaceholder')}
                  className={styles.endpointUrlInput}
                  disabled={saving}
                />
                <Input
                  value={addPath}
                  onChange={(event) => {
                    setAddPath(event.target.value);
                    setAddError(null);
                  }}
                  onPressEnter={handleSubmitEndpoint}
                  placeholder={pathPlaceholder}
                  aria-label={t('plugins.accounts.custom.endpointsModal.addPathPlaceholder')}
                  className={styles.endpointPathInput}
                  disabled={saving}
                />
                <button
                  type="button"
                  className={`${styles.smallButton} ${styles.smallButtonPrimary}`}
                  disabled={
                    saving
                    || !addProtocol
                    || (!editingEndpointProtocol && availableAddProtocols.length === 0)
                  }
                  onClick={handleSubmitEndpoint}
                >
                  {editingEndpointProtocol ? (
                    <Check size={13} aria-hidden="true" />
                  ) : (
                    <Plus size={13} aria-hidden="true" />
                  )}
                  <span>
                    {editingEndpointProtocol
                      ? t('plugins.accounts.custom.endpointsModal.saveEndpointEdit')
                      : t('plugins.accounts.custom.endpointsModal.add')}
                  </span>
                </button>
                {editingEndpointProtocol ? (
                  <button
                    type="button"
                    className={styles.smallButton}
                    disabled={saving}
                    onClick={resetEndpointDraft}
                  >
                    <X size={13} aria-hidden="true" />
                    <span>{t('plugins.accounts.custom.endpointsModal.cancelEdit')}</span>
                  </button>
                ) : null}
              </div>

              {selectedDefaultPath.includes('{model}') ? (
                <span className={styles.endpointPathHint}>
                  {t('plugins.accounts.custom.endpointsModal.pathModelHint', {
                    placeholder: '{model}',
                  })}
                </span>
              ) : null}

              {addError ? <InlineNotice type="error" title={addError} /> : null}
            </div>

            <div className={styles.sectionCard}>
              <div className={styles.sectionHeaderRow}>
                <div className={styles.sectionTitleGroup}>
                  <h3 className={styles.modalSectionTitle}>
                    {t('plugins.accounts.custom.endpointsModal.modelSectionTitle')}
                  </h3>
                  <p className={styles.sectionHint}>
                    {t('plugins.accounts.custom.endpointsModal.modelSectionHint')}
                  </p>
                </div>
              </div>

              <div className={styles.modelProtocolAddRow}>
                <ImeSafeAutoComplete
                  value={modelDraft}
                  options={modelOptions}
                  onChange={(value) => {
                    setModelDraft(value);
                    setModelError(null);
                  }}
                  placeholder={t('plugins.accounts.custom.endpointsModal.modelPlaceholder')}
                  aria-label={t('plugins.accounts.custom.endpointsModal.modelPlaceholder')}
                  className={styles.modelProtocolModelInput}
                  disabled={saving}
                />
                <Select
                  mode="multiple"
                  value={protocolDraft}
                  onChange={(values: CustomChannelProtocol[]) => {
                    setProtocolDraft(values);
                    setModelError(null);
                  }}
                  options={modelProtocolOptions}
                  placeholder={t('plugins.accounts.custom.endpointsModal.modelProtocolsPlaceholder')}
                  aria-label={t('plugins.accounts.custom.endpointsModal.modelProtocolsPlaceholder')}
                  className={styles.modelProtocolSelect}
                  popupMatchSelectWidth={false}
                  disabled={saving || effectiveProtocols.length === 0}
                />
                <button
                  type="button"
                  className={`${styles.smallButton} ${styles.smallButtonPrimary}`}
                  disabled={
                    saving
                    || trimmedModelDraft === ''
                    || protocolDraft.length === 0
                  }
                  onClick={handleAddModelProtocol}
                >
                  {editingModel ? (
                    <Check size={13} aria-hidden="true" />
                  ) : (
                    <Plus size={13} aria-hidden="true" />
                  )}
                  <span>
                    {editingModel
                      ? t('plugins.accounts.custom.endpointsModal.saveModelProtocol')
                      : t('plugins.accounts.custom.endpointsModal.addModelProtocol')}
                  </span>
                </button>
                {editingModel ? (
                  <button
                    type="button"
                    className={styles.smallButton}
                    disabled={saving}
                    onClick={resetModelEditor}
                  >
                    <X size={13} aria-hidden="true" />
                    <span>{t('plugins.accounts.custom.endpointsModal.cancelEdit')}</span>
                  </button>
                ) : null}
              </div>

              {duplicateModelHint ? (
                <InlineNotice
                  type="warning"
                  title={t('plugins.accounts.custom.endpointsModal.duplicateModelHint', {
                    model: duplicateModelHint,
                  })}
                />
              ) : null}

              {modelError ? <InlineNotice type="error" title={modelError} /> : null}

              {modelProtocols.length === 0 ? (
                <div className={styles.inlineEmpty}>
                  {t('plugins.accounts.custom.endpointsModal.modelEmpty')}
                </div>
              ) : (
                <div className={styles.overrideList}>
                  {modelProtocols.map((entry) => (
                    <div key={entry.model} className={styles.overrideRow}>
                      <span className={styles.modelProtocolIdentity}>
                        <Switch
                          size="small"
                          checked={entry.enabled}
                          disabled={saving}
                          aria-label={t(
                            'plugins.accounts.custom.endpointsModal.toggleModelProtocol',
                            { model: entry.model },
                          )}
                          onChange={(checked) => handleToggleModelProtocol(entry.model, checked)}
                        />
                        <code
                          className={styles.modelProtocolName}
                          title={entry.model}
                        >
                          {entry.model}
                        </code>
                      </span>
                      <span className={styles.modelProtocolBadges}>
                        {entry.protocols.map((protocol) => (
                          <EndpointProtocolBadge key={protocol} protocol={protocol} />
                        ))}
                      </span>
                      <span className={styles.modelProtocolActions}>
                        <Tooltip
                          title={t('plugins.accounts.custom.endpointsModal.editModelProtocol')}
                        >
                          <button
                            type="button"
                            className={styles.rowIconButton}
                            aria-label={t(
                              'plugins.accounts.custom.endpointsModal.editModelProtocol',
                            )}
                            disabled={saving}
                            onClick={() => handleStartEditModelProtocol(entry)}
                          >
                            <Pencil size={14} aria-hidden="true" />
                          </button>
                        </Tooltip>
                        <Tooltip
                          title={t('plugins.accounts.custom.endpointsModal.removeModelProtocol')}
                        >
                          <button
                            type="button"
                            className={`${styles.rowIconButton} ${styles.rowIconButtonDanger}`}
                            aria-label={t(
                              'plugins.accounts.custom.endpointsModal.removeModelProtocol',
                            )}
                            disabled={saving}
                            onClick={() => handleRemoveModelProtocol(entry.model)}
                          >
                            <Trash2 size={14} aria-hidden="true" />
                          </button>
                        </Tooltip>
                      </span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          </>
        ) : null}

        {formError ? <InlineNotice type="error" title={formError} /> : null}

        <div className={styles.footerActions}>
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
            disabled={saving || !channel}
            onClick={() => void handleSave()}
          >
            <span>
              {saving
                ? t('plugins.accounts.custom.endpointsModal.saving')
                : t('plugins.accounts.custom.endpointsModal.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CustomChannelEndpointsModal;
