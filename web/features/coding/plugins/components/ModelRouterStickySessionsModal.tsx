import React from 'react';
import {
  App,
  AppButton,
  AppSearchInput,
  Button,
  InlineNotice,
  Modal,
  Popover,
  Spin,
  Tooltip,
} from '@/ui';
import { GitFork, Lock, RefreshCw, Waypoints } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  clearPluginModelRouterStickySessions,
  deletePluginModelRouterStickySession,
  listPluginModelRouterStickySessions,
  rebindPluginModelRouterStickySession,
  type ModelRouterDefaultStickyMode,
  type ModelRouterStickyRebindCandidate,
  type ModelRouterStickySessionView,
  type PluginModelRouterStickySnapshot,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  filterStickySessions,
  formatStickyCountdown,
  formatStickyLastUsedTime,
  resolveStickyDisplayTitle,
  truncateSessionKey,
} from '../utils/stickySessionHelpers';
import styles from './ModelRouterStickySessionsModal.module.less';

interface ModelRouterStickySessionsModalProps {
  open: boolean;
  /** Null lists every model's bindings; a model ID scopes the dialog to one route. */
  modelId: string | null;
  /** Display name of the scoped route; falls back to the model ID. */
  modelDisplayName?: string | null;
  onClose: () => void;
}

function stickySessionId(session: ModelRouterStickySessionView): string {
  return `${session.modelId}::${session.sessionKey}`;
}

const ModelRouterStickySessionsModal: React.FC<ModelRouterStickySessionsModalProps> = ({
  open,
  modelId,
  modelDisplayName,
  onClose,
}) => {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();

  const [snapshot, setSnapshot] = React.useState<PluginModelRouterStickySnapshot | null>(null);
  const [snapshotAtMs, setSnapshotAtMs] = React.useState(() => Date.now());
  const [clockMs, setClockMs] = React.useState(() => Date.now());
  const [loading, setLoading] = React.useState(false);
  const [refreshing, setRefreshing] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [search, setSearch] = React.useState('');
  const [rebindOpenKey, setRebindOpenKey] = React.useState<string | null>(null);
  const [rebindingKey, setRebindingKey] = React.useState<string | null>(null);
  const [removingKey, setRemovingKey] = React.useState<string | null>(null);
  const [clearing, setClearing] = React.useState(false);
  const requestSeqRef = React.useRef(0);

  const loadSnapshot = React.useCallback(async (silent: boolean) => {
    const seq = requestSeqRef.current + 1;
    requestSeqRef.current = seq;
    if (silent) {
      setRefreshing(true);
    } else {
      setLoading(true);
    }
    try {
      const next = await listPluginModelRouterStickySessions(modelId);
      if (seq !== requestSeqRef.current) {
        return;
      }
      const now = Date.now();
      setSnapshot(next);
      setSnapshotAtMs(now);
      setClockMs(now);
      setLoadError(null);
    } catch (error) {
      if (seq !== requestSeqRef.current) {
        return;
      }
      setLoadError(formatPluginError(error));
    } finally {
      if (seq === requestSeqRef.current) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [modelId]);

  React.useEffect(() => {
    if (!open) {
      // Invalidate any in-flight response and reset the transient dialog state.
      requestSeqRef.current += 1;
      setSnapshot(null);
      setLoadError(null);
      setSearch('');
      setLoading(false);
      setRefreshing(false);
      setRebindOpenKey(null);
      setRebindingKey(null);
      setRemovingKey(null);
      setClearing(false);
      return;
    }
    setSnapshot(null);
    setLoadError(null);
    setSearch('');
    setRebindOpenKey(null);
    setRebindingKey(null);
    setRemovingKey(null);
    setClearing(false);
    void loadSnapshot(false);
  }, [loadSnapshot, open]);

  // The countdown ticks locally once per second while the dialog is open; no
  // per-second backend polling is needed.
  React.useEffect(() => {
    if (!open) {
      return;
    }
    const timer = window.setInterval(() => {
      setClockMs(Date.now());
    }, 1000);
    return () => window.clearInterval(timer);
  }, [open]);

  const sessions = snapshot?.sessions;
  const filteredSessions = React.useMemo(
    () => filterStickySessions(sessions ?? [], search),
    [search, sessions],
  );
  const elapsedSecs = Math.max(0, Math.floor((clockMs - snapshotAtMs) / 1000));
  const totalCount = snapshot?.totalCount ?? 0;
  const hasSearch = search.trim().length > 0;

  const stickyModeLabel = (mode: ModelRouterDefaultStickyMode): string => {
    if (mode === 'disabled') {
      return t('plugins.routes.stickySessions.modeDisabled');
    }
    if (mode === 'prefer_previous_within_priority') {
      return t('plugins.routes.stickySessions.modePreferPreviousWithinPriority');
    }
    return t('plugins.routes.stickySessions.modePreferPreviousChannel');
  };

  const handleCopySessionKey = async (session: ModelRouterStickySessionView) => {
    try {
      await copyTextToClipboard(session.sessionKey);
      message.success(t('plugins.routes.stickySessions.sessionKeyCopied'));
    } catch (error) {
      message.error(t('plugins.routes.stickySessions.copyFailed', {
        error: formatPluginError(error),
      }));
    }
  };

  const handleRebind = async (
    session: ModelRouterStickySessionView,
    candidate: ModelRouterStickyRebindCandidate,
  ) => {
    if (rebindingKey || removingKey || clearing) {
      return;
    }
    setRebindOpenKey(null);
    setRebindingKey(stickySessionId(session));
    try {
      await rebindPluginModelRouterStickySession({
        sessionKey: session.sessionKey,
        modelId: session.modelId,
        targetId: candidate.targetId,
      });
      message.success(t('plugins.routes.stickySessions.rebindSuccess', {
        channel: candidate.providerName || candidate.providerId,
        model: candidate.targetModel,
      }));
      await loadSnapshot(true);
    } catch (error) {
      message.error(t('plugins.routes.stickySessions.rebindFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setRebindingKey(null);
    }
  };

  const handleRemove = async (session: ModelRouterStickySessionView) => {
    if (rebindingKey || removingKey || clearing) {
      return;
    }
    setRebindOpenKey(null);
    setRemovingKey(stickySessionId(session));
    try {
      await deletePluginModelRouterStickySession({
        sessionKey: session.sessionKey,
        modelId: session.modelId,
      });
      setSnapshot((current) => {
        if (!current) {
          return current;
        }
        const nextSessions = current.sessions.filter(
          (item) => item.sessionKey !== session.sessionKey || item.modelId !== session.modelId,
        );
        const removedCount = current.sessions.length - nextSessions.length;
        return {
          ...current,
          totalCount: Math.max(0, current.totalCount - removedCount),
          sessions: nextSessions,
        };
      });
      message.success(t('plugins.routes.stickySessions.removeSuccess'));
    } catch (error) {
      message.error(t('plugins.routes.stickySessions.removeFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setRemovingKey(null);
    }
  };

  const handleClearAll = () => {
    if (totalCount === 0 || clearing || rebindingKey || removingKey) {
      return;
    }
    const scopedModelName = modelDisplayName || modelId;
    modal.confirm({
      title: t('plugins.routes.stickySessions.clearConfirmTitle'),
      content: modelId && scopedModelName
        ? t('plugins.routes.stickySessions.clearModelConfirmContent', { model: scopedModelName })
        : t('plugins.routes.stickySessions.clearAllConfirmContent'),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        setClearing(true);
        try {
          const cleared = await clearPluginModelRouterStickySessions(modelId);
          message.success(t('plugins.routes.stickySessions.clearSuccess', { count: cleared }));
          await loadSnapshot(true);
        } catch (error) {
          message.error(t('plugins.routes.stickySessions.clearFailed', {
            error: formatPluginError(error),
          }));
        } finally {
          setClearing(false);
        }
      },
    });
  };

  const renderSessionCard = (session: ModelRouterStickySessionView) => {
    const sessionId = stickySessionId(session);
    const { primary, secondary } = resolveStickyDisplayTitle(session);
    const remainingSecs = Math.max(0, session.remainingSecs - elapsedSecs);
    const expired = remainingSecs <= 0;
    const countdownText = expired
      ? t('plugins.routes.stickySessions.expired')
      : t('plugins.routes.stickySessions.expiresIn', {
        time: formatStickyCountdown(remainingSecs),
      });
    const keyName = session.apiKeyId
      ? (session.apiKeyName || session.apiKeyId)
      : t('plugins.routes.stickySessions.defaultKey');
    const sessionBusy = rebindingKey === sessionId || removingKey === sessionId;
    const actionsDisabled = sessionBusy || clearing;
    const candidates = session.rebindCandidates ?? [];
    const hasCandidates = candidates.length > 0;
    const rebindPopoverOpen = rebindOpenKey === sessionId;

    const rebindButton = (
      <AppButton
        size="sm"
        variant="subtle"
        loading={rebindingKey === sessionId}
        disabled={actionsDisabled || !hasCandidates}
      >
        {t('plugins.routes.stickySessions.rebind')}
      </AppButton>
    );

    return (
      <div key={sessionId} className={styles.sessionCard}>
        <span className={styles.sessionIcon} aria-hidden="true">
          <GitFork size={15} />
        </span>
        <div className={styles.sessionMain}>
          <span className={styles.sessionPrimary} title={primary}>{primary}</span>
          {secondary ? (
            <span className={styles.sessionSecondary} title={secondary}>{secondary}</span>
          ) : null}
          <div className={styles.sessionMeta}>
            {!modelId ? (
              <span
                className={styles.modelPill}
                title={session.modelDisplayName || session.modelId}
              >
                {session.modelId}
              </span>
            ) : null}
            {session.sessionSource ? (
              <span
                className={`${styles.metaPill} ${styles.metaPillAccent}`}
                title={session.sessionSource}
              >
                {session.sessionSource}
              </span>
            ) : null}
            <span className={styles.metaPill} title={keyName}>
              {t('plugins.routes.stickySessions.keyLabel', { key: keyName })}
            </span>
            <Tooltip
              title={`${session.sessionKey} · ${t('plugins.routes.stickySessions.copySessionKeyHint')}`}
            >
              <button
                type="button"
                className={styles.sessionKeyButton}
                aria-label={t('plugins.routes.stickySessions.copySessionKeyLabel', {
                  key: truncateSessionKey(session.sessionKey),
                })}
                onClick={() => void handleCopySessionKey(session)}
              >
                {truncateSessionKey(session.sessionKey)}
              </button>
            </Tooltip>
            <span className={styles.hitCount}>
              {t('plugins.routes.stickySessions.hitCount', { count: session.hitCount })}
            </span>
          </div>
          <span className={styles.lastUsed}>
            {t('plugins.routes.stickySessions.lastUsed', {
              time: formatStickyLastUsedTime(session.lastUsedAt),
            })}
          </span>
        </div>
        <div className={styles.sessionSide}>
          <span className={`${styles.countdown} ${expired ? styles.countdownExpired : ''}`}>
            {countdownText}
          </span>
          <div className={styles.sessionActions}>
            {hasCandidates ? (
              <Popover
                trigger="click"
                placement="bottomRight"
                arrow={false}
                open={rebindPopoverOpen}
                onOpenChange={(nextOpen) => {
                  setRebindOpenKey((current) => {
                    if (nextOpen) {
                      return sessionId;
                    }
                    // Closing a stale popover must not collapse the popover
                    // that was just opened on another session card.
                    return current === sessionId ? null : current;
                  });
                }}
                rootClassName={styles.popoverRoot}
                content={(
                  <div className={styles.popoverContent}>
                    <span className={styles.popoverTitle}>
                      {t('plugins.routes.stickySessions.rebindPopoverTitle')}
                    </span>
                    <div className={styles.candidateList}>
                      {candidates.map((candidate) => (
                        <button
                          key={candidate.targetId}
                          type="button"
                          className={styles.candidateItem}
                          disabled={actionsDisabled}
                          onClick={() => void handleRebind(session, candidate)}
                        >
                          <span className={styles.candidateMain}>
                            <span className={styles.candidateChannel}>
                              {candidate.providerName || candidate.providerId}
                              {' · '}
                              {candidate.targetModel}
                            </span>
                            <span className={styles.candidateMeta}>
                              <span className={styles.priorityTag}>
                                {t('plugins.routes.priorityShort', {
                                  priority: candidate.priority,
                                })}
                              </span>
                              {candidate.cooling ? (
                                <span className={styles.candidateWarning}>
                                  {t('plugins.routes.stickySessions.candidateCooling')}
                                </span>
                              ) : null}
                              {candidate.rateLimitExhausted ? (
                                <span className={styles.candidateWarning}>
                                  {t('plugins.routes.stickySessions.candidateRateLimited')}
                                </span>
                              ) : null}
                            </span>
                          </span>
                        </button>
                      ))}
                    </div>
                  </div>
                )}
              >
                {rebindButton}
              </Popover>
            ) : (
              <Tooltip title={t('plugins.routes.stickySessions.rebindDisabled')}>
                <span className={styles.actionTooltipHost}>{rebindButton}</span>
              </Tooltip>
            )}
            <AppButton
              size="sm"
              loading={removingKey === sessionId}
              disabled={actionsDisabled}
              onClick={() => void handleRemove(session)}
            >
              {t('plugins.routes.stickySessions.remove')}
            </AppButton>
          </div>
        </div>
      </div>
    );
  };

  const modalTitle = modelId
    ? t('plugins.routes.stickySessions.titleModel', { model: modelDisplayName || modelId })
    : t('plugins.routes.stickySessions.titleAll');
  const showInitialLoading = loading || (!snapshot && !loadError);

  return (
    <Modal
      open={open}
      centered
      width="min(820px, 92vw)"
      footer={null}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
      title={(
        <div className={styles.titleBar}>
          <span className={styles.titleText}>
            <Lock size={15} className={styles.titleIcon} aria-hidden="true" />
            <span className={styles.titleLabel} title={modalTitle}>{modalTitle}</span>
          </span>
          <AppButton
            size="sm"
            variant="ghost"
            icon={(
              <RefreshCw
                size={13}
                className={refreshing || loading ? styles.spin : undefined}
                aria-hidden="true"
              />
            )}
            disabled={loading || refreshing}
            onClick={() => void loadSnapshot(Boolean(snapshot))}
          >
            {t('common.refresh')}
          </AppButton>
        </div>
      )}
    >
      <div className={styles.content}>
        {snapshot ? (
          <div className={styles.summaryRow}>
            <span
              className={`${styles.modePill} ${
                snapshot.stickyMode === 'disabled' ? styles.modePillOff : ''
              }`}
            >
              {stickyModeLabel(snapshot.stickyMode)}
            </span>
            <span className={styles.summaryCount}>
              {hasSearch
                ? t('plugins.routes.stickySessions.filteredCount', {
                  shown: filteredSessions.length,
                  total: snapshot.totalCount,
                })
                : t('plugins.routes.stickySessions.activeCount', {
                  count: snapshot.totalCount,
                })}
            </span>
            <span className={styles.summaryTtl}>
              {t('plugins.routes.stickySessions.ttl', {
                minutes: Math.max(1, Math.round(snapshot.stickyTtlSecs / 60)),
              })}
            </span>
          </div>
        ) : null}

        <InlineNotice type="info" title={t('plugins.routes.stickySessions.notice')} />

        <AppSearchInput
          value={search}
          onChange={setSearch}
          placeholder={t('plugins.routes.stickySessions.searchPlaceholder')}
          clearLabel={t('common.clearSearch')}
          ariaLabel={t('plugins.routes.stickySessions.searchLabel')}
          className={styles.searchInput}
        />

        {loadError ? (
          <InlineNotice
            type="error"
            title={t('plugins.routes.stickySessions.loadFailed', { error: loadError })}
            action={(
              <AppButton
                size="sm"
                variant="subtle"
                disabled={loading || refreshing}
                onClick={() => void loadSnapshot(false)}
              >
                {t('common.retry')}
              </AppButton>
            )}
          />
        ) : null}

        {showInitialLoading ? (
          <div className={styles.loading}>
            <Spin size="small" />
            <span>{t('common.loading')}</span>
          </div>
        ) : snapshot ? (
          <div
            className={styles.listScroll}
            role="region"
            aria-label={t('plugins.routes.stickySessions.listLabel')}
          >
            {sessions && sessions.length > 0 ? (
              filteredSessions.length > 0 ? (
                filteredSessions.map(renderSessionCard)
              ) : (
                <div className={styles.emptyState}>
                  <span className={styles.emptyIcon}>
                    <Waypoints size={17} aria-hidden="true" />
                  </span>
                  <span className={styles.emptyTitle}>
                    {t('plugins.routes.stickySessions.noMatch')}
                  </span>
                </div>
              )
            ) : (
              <div className={styles.emptyState}>
                <span className={styles.emptyIcon}>
                  <Waypoints size={17} aria-hidden="true" />
                </span>
                <span className={styles.emptyTitle}>
                  {snapshot.stickyMode === 'disabled'
                    ? t('plugins.routes.stickySessions.emptyDisabledTitle')
                    : t('plugins.routes.stickySessions.emptyTitle')}
                </span>
                <p className={styles.emptyDesc}>
                  {snapshot.stickyMode === 'disabled'
                    ? t('plugins.routes.stickySessions.emptyDisabledDesc')
                    : t('plugins.routes.stickySessions.emptyDesc')}
                </p>
              </div>
            )}
          </div>
        ) : null}

        <div className={styles.footer}>
          <div className={styles.footerLeft}>
            <AppButton
              variant="danger"
              loading={clearing}
              disabled={totalCount === 0
                || clearing
                || rebindingKey !== null
                || removingKey !== null}
              onClick={handleClearAll}
            >
              {modelId
                ? t('plugins.routes.stickySessions.clearModel')
                : t('plugins.routes.stickySessions.clearAll')}
            </AppButton>
          </div>
          <div className={styles.footerActions}>
            <Button type="primary" onClick={onClose}>
              {t('plugins.routes.stickySessions.done')}
            </Button>
          </div>
        </div>
      </div>
    </Modal>
  );
};

export default ModelRouterStickySessionsModal;
