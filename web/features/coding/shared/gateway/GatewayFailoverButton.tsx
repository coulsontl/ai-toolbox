import React from 'react';
import { listen } from '@tauri-apps/api/event';
import { AlertTriangle, CheckCircle2, Loader2, Network, RotateCcw, ShieldCheck, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  DEFAULT_AGGREGATE_SEPARATOR,
  disengageProxyGatewayFailover,
  engageProxyGatewayFailover,
  getProxyGatewayCliStatus,
  restoreProxyGatewayCliDirect,
  type GatewayCliKey,
  type GatewayCliTakeoverStatus,
} from '@/services';
import { refreshTrayMenu } from '@/services/appApi';
import {
  isGatewayAggregateMode,
  isGatewayProxyMode,
  restoreDirectUnavailableHintKey,
  type GatewayProxyReason,
} from './providerProtocol';
import { buildGatewayAggregateSitePreviewSlug } from './gatewayAggregateConfig';
import styles from './GatewayFailoverButton.module.less';
import chipStyles from './gatewayStatusChip.module.less';

type SupportedGatewayCliKey = Extract<GatewayCliKey, 'claude' | 'codex' | 'grok' | 'kimi' | 'gemini' | 'antigravity' | 'claude_desktop'>;
type ActionKind = 'load' | 'enableFailover' | 'disableFailover' | 'restore';
type NoticeKind = 'success' | 'error' | 'info';

interface GatewayFailoverButtonProps {
  cliKey: SupportedGatewayCliKey;
  status?: GatewayCliTakeoverStatus | null;
  primaryProviderNeedsGatewayProxy?: boolean;
  primaryProviderNeedsProxyReason?: GatewayProxyReason;
  onStatusChange?: (status: GatewayCliTakeoverStatus) => void;
  /** Called after a successful takeover / failover / restore rewrote the CLI config. */
  onConfigChanged?: () => void;
}

interface NoticeState {
  kind: NoticeKind;
  text: string;
}

const joinClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

const formatGatewayError = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

const isGatewayProxyActive = (status: GatewayCliTakeoverStatus | null) =>
  isGatewayProxyMode(status?.mode);

// Every status read carries both a request sequence and the revision that was
// current when it started.  A newer read supersedes older reads by request
// number; an authoritative command result or external status update supersedes
// all in-flight reads by revision.
const createGatewayStatusRevisionGuard = () => {
  let request = 0;
  let revision = 0;

  return {
    beginRequest: () => ({ request: ++request, revision }),
    invalidate: () => {
      revision += 1;
    },
    isCurrent: (token: { request: number; revision: number }) =>
      token.request === request && token.revision === revision,
  };
};

const GatewayFailoverButton: React.FC<GatewayFailoverButtonProps> = ({
  cliKey,
  status: externalStatus,
  primaryProviderNeedsGatewayProxy = false,
  primaryProviderNeedsProxyReason = null,
  onStatusChange,
  onConfigChanged,
}) => {
  const { t } = useTranslation();
  const [status, setStatus] = React.useState<GatewayCliTakeoverStatus | null>(null);
  const [busyAction, setBusyAction] = React.useState<ActionKind | null>('load');
  const [open, setOpen] = React.useState(false);
  const [notice, setNotice] = React.useState<NoticeState | null>(null);
  const statusGuardRef = React.useRef(createGatewayStatusRevisionGuard());
  const actionRequestRef = React.useRef(0);

  React.useEffect(() => {
    statusGuardRef.current.invalidate();
    setStatus(externalStatus ?? null);
    setBusyAction((current) => (current === 'load' ? null : current));
  }, [externalStatus]);

  const refreshStatus = React.useCallback(async () => {
    const token = statusGuardRef.current.beginRequest();
    const nextStatus = await getProxyGatewayCliStatus(cliKey);
    if (statusGuardRef.current.isCurrent(token)) {
      statusGuardRef.current.invalidate();
      setStatus(nextStatus);
      onStatusChange?.(nextStatus);
    }
    return nextStatus;
  }, [cliKey, onStatusChange]);

  const refreshTrayAfterGatewayChange = React.useCallback(() => {
    void refreshTrayMenu().catch((error) => {
      console.error('Failed to refresh tray menu after gateway change:', error);
    });
  }, []);

  React.useEffect(() => {
    let disposed = false;
    const token = statusGuardRef.current.beginRequest();

    const loadStatus = async () => {
      if (!disposed && statusGuardRef.current.isCurrent(token)) {
        setBusyAction('load');
      }
      try {
        const nextStatus = await getProxyGatewayCliStatus(cliKey);
        if (disposed || !statusGuardRef.current.isCurrent(token)) {
          return;
        }
        statusGuardRef.current.invalidate();
        setStatus(nextStatus);
        onStatusChange?.(nextStatus);
        setBusyAction(null);
      } catch (error) {
        if (!disposed && statusGuardRef.current.isCurrent(token)) {
          setNotice({
            kind: 'error',
            text: t('gateway.takeover.notice.loadFailed', { error: formatGatewayError(error) }),
          });
        }
      } finally {
        if (!disposed && statusGuardRef.current.isCurrent(token)) {
          setBusyAction(null);
        }
      }
    };

    void loadStatus();

    return () => {
      disposed = true;
      statusGuardRef.current.invalidate();
    };
  }, [cliKey, onStatusChange, t]);

  React.useEffect(() => {
    let disposed = false;
    const unlistenPromise = listen<boolean>('gateway-running-changed', () => {
      if (!disposed) {
        void refreshStatus().catch(() => undefined);
      }
    });

    return () => {
      disposed = true;
      statusGuardRef.current.invalidate();
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, [refreshStatus]);

  React.useEffect(() => () => {
    statusGuardRef.current.invalidate();
    actionRequestRef.current += 1;
  }, [cliKey]);

  const visible = isGatewayProxyActive(status);
  const failoverActive = status?.mode === 'failover';
  // Aggregate has its own takeover state but no failover toggle: the site list
  // lives in the gateway settings aggregate block, so only "restore direct"
  // stays actionable here.
  const aggregateActive = isGatewayAggregateMode(status?.mode);
  const canRestoreDirect = Boolean(status?.can_restore_direct);
  const restoreDirectUnavailableTitle = t(
    restoreDirectUnavailableHintKey(primaryProviderNeedsProxyReason),
    { cli: t(`settings.gateway.cli.${cliKey}`) },
  );
  const dot = failoverActive || aggregateActive ? (status?.dot ?? 'gray') : 'gray';
  const statusMessage = status?.message ?? t('gateway.takeover.buttonTooltip');
  const actionLabel = failoverActive
    ? t('gateway.failover.disengageButton')
    : aggregateActive
      ? t('gateway.takeover.statusButton')
      : t('gateway.failover.button');
  // Aggregate sites are addressed by model prefix; the label the model list
  // shows for each (site, model) pair is the concrete thing to display.
  const aggregateSeparator = status?.aggregate?.separator ?? DEFAULT_AGGREGATE_SEPARATOR;
  const aggregateAliases = status?.aggregate?.aliases ?? {};
  const aggregateNaming = status?.aggregate?.naming ?? 'site_model';
  const aggregateSiteIds = status?.aggregate?.provider_ids ?? [];

  const handleOpen = (event: React.MouseEvent<HTMLButtonElement>) => {
    event.preventDefault();
    event.stopPropagation();
    setNotice(null);
    setOpen(true);
  };

  const handleClose = (event?: React.MouseEvent<HTMLButtonElement>) => {
    event?.preventDefault();
    event?.stopPropagation();
    setOpen(false);
  };

  const handleToggleFailover = async (event: React.MouseEvent<HTMLButtonElement>) => {
    event.preventDefault();
    event.stopPropagation();
    const nextBusyAction: ActionKind = failoverActive ? 'disableFailover' : 'enableFailover';
    const actionRequest = ++actionRequestRef.current;
    statusGuardRef.current.invalidate();
    setBusyAction(nextBusyAction);
    setNotice(null);
    try {
      const nextStatus = failoverActive
        ? await disengageProxyGatewayFailover(cliKey)
        : await engageProxyGatewayFailover(cliKey);
      if (actionRequest !== actionRequestRef.current) {
        return;
      }
      statusGuardRef.current.invalidate();
      setStatus(nextStatus);
      onStatusChange?.(nextStatus);
      refreshTrayAfterGatewayChange();
      setNotice({
        kind: 'success',
        text: failoverActive
          ? t('gateway.failover.notice.disabled')
          : t('gateway.failover.notice.enabled'),
      });
      setOpen(false);
      onConfigChanged?.();
    } catch (error) {
      if (actionRequest !== actionRequestRef.current) {
        return;
      }
      setNotice({
        kind: 'error',
        text: failoverActive
          ? t('gateway.failover.notice.disableFailed', { error: formatGatewayError(error) })
          : t('gateway.failover.notice.enableFailed', { error: formatGatewayError(error) }),
      });
      await refreshStatus().catch(() => undefined);
    } finally {
      if (actionRequest === actionRequestRef.current) {
        setBusyAction(null);
      }
    }
  };

  const handleRestoreDirect = async (event: React.MouseEvent<HTMLButtonElement>) => {
    event.preventDefault();
    event.stopPropagation();
    if (primaryProviderNeedsGatewayProxy) {
      setNotice({
        kind: 'info',
        text: restoreDirectUnavailableTitle,
      });
      return;
    }
    const actionRequest = ++actionRequestRef.current;
    statusGuardRef.current.invalidate();
    setBusyAction('restore');
    setNotice(null);
    try {
      const nextStatus = await restoreProxyGatewayCliDirect(cliKey);
      if (actionRequest !== actionRequestRef.current) {
        return;
      }
      statusGuardRef.current.invalidate();
      setStatus(nextStatus);
      onStatusChange?.(nextStatus);
      refreshTrayAfterGatewayChange();
      setNotice({
        kind: 'success',
        text: t('gateway.proxy.notice.restored'),
      });
      setOpen(false);
      onConfigChanged?.();
    } catch (error) {
      if (actionRequest !== actionRequestRef.current) {
        return;
      }
      setNotice({
        kind: 'error',
        text: t('gateway.proxy.notice.restoreFailed', { error: formatGatewayError(error) }),
      });
      await refreshStatus().catch(() => undefined);
    } finally {
      if (actionRequest === actionRequestRef.current) {
        setBusyAction(null);
      }
    }
  };

  if (!visible) {
    return null;
  }

  return (
    <span className={chipStyles.shell} onClick={(event) => event.stopPropagation()}>
      <button
        type="button"
        className={joinClassNames(chipStyles.chip, failoverActive && chipStyles.chipActive)}
        title={statusMessage}
        onClick={handleOpen}
      >
        <span className={joinClassNames(chipStyles.dot, chipStyles[`dot_${dot}`])} aria-hidden="true" />
        <span>{actionLabel}</span>
      </button>

      {open ? (
        <div className={styles.overlay} role="presentation" onClick={() => setOpen(false)}>
          <div
            className={styles.dialog}
            role="dialog"
            aria-modal="true"
            aria-labelledby={`gateway-failover-title-${cliKey}`}
            onClick={(event) => event.stopPropagation()}
          >
            <div className={styles.dialogHeader}>
              <div className={styles.dialogTitleBlock}>
                <span className={styles.dialogIcon}>
                  <Network size={16} aria-hidden="true" />
                </span>
                <div>
                  <h3 id={`gateway-failover-title-${cliKey}`}>
                    {t('gateway.failover.confirmTitle', {
                      cli: t(`settings.gateway.cli.${cliKey}`),
                    })}
                  </h3>
                  <p>{statusMessage}</p>
                </div>
              </div>
              <button
                type="button"
                className={styles.iconButton}
                aria-label={t('common.close')}
                onClick={handleClose}
              >
                <X size={15} aria-hidden="true" />
              </button>
            </div>

            <div className={styles.dialogBody}>
              {(failoverActive || aggregateActive) && (
                <div className={styles.stateRow}>
                  <span className={joinClassNames(chipStyles.dot, chipStyles[`dot_${dot}`])} aria-hidden="true" />
                  <span>{t(`gateway.takeover.state.${status?.state ?? 'direct'}`)}</span>
                  {status?.mode ? (
                    <span className={styles.modeLabel}>
                      {t(`gateway.failover.mode.${status.mode}`)}
                    </span>
                  ) : null}
                </div>
              )}

              <div className={styles.effectList}>
                {aggregateActive ? (
                  <>
                    <div>
                      <CheckCircle2 size={14} aria-hidden="true" />
                      <span>{t('gateway.aggregate.effects.crossSiteList')}</span>
                    </div>
                    <div>
                      <ShieldCheck size={14} aria-hidden="true" />
                      <span>{t('gateway.aggregate.effects.settingsManaged')}</span>
                    </div>
                    <div>
                      <AlertTriangle size={14} aria-hidden="true" />
                      <span>{t('gateway.aggregate.effects.applyDisabled')}</span>
                    </div>
                  </>
                ) : (
                  <>
                    <div>
                      <CheckCircle2 size={14} aria-hidden="true" />
                      <span>{t('gateway.failover.effects.singleProxy')}</span>
                    </div>
                    <div>
                      <ShieldCheck size={14} aria-hidden="true" />
                      <span>{t('gateway.failover.effects.p0Pinned')}</span>
                    </div>
                    <div>
                      <CheckCircle2 size={14} aria-hidden="true" />
                      <span>{t('gateway.failover.effects.providerOrder')}</span>
                    </div>
                    <div>
                      <AlertTriangle size={14} aria-hidden="true" />
                      <span>{t('gateway.failover.effects.applyDisabled')}</span>
                    </div>
                  </>
                )}
              </div>

              {aggregateActive && aggregateSiteIds.length ? (
                <div className={styles.priorityList}>
                  <span className={styles.targetTitle}>
                    {t('gateway.aggregate.sites', { count: aggregateSiteIds.length })}
                  </span>
                  <div>
                    {aggregateSiteIds.map((siteId) => (
                      <code key={siteId}>
                        {buildGatewayAggregateSitePreviewSlug(
                          siteId,
                          aggregateSeparator,
                          aggregateNaming,
                          aggregateAliases,
                        )}
                      </code>
                    ))}
                  </div>
                </div>
              ) : null}

              {failoverActive && status?.provider_priorities.length ? (
                <div className={styles.priorityList}>
                  <span className={styles.targetTitle}>{t('gateway.failover.priorities')}</span>
                  <div>
                    {status.provider_priorities.map((entry) => (
                      <code key={entry.provider_id}>{entry.label}</code>
                    ))}
                  </div>
                </div>
              ) : null}

              {status?.managed_targets.length ? (
                <div className={styles.targetList}>
                  <span className={styles.targetTitle}>{t('gateway.takeover.targets')}</span>
                  {status.managed_targets.map((target) => (
                    <code key={`${target.kind}:${target.path}`}>{target.path}</code>
                  ))}
                </div>
              ) : null}

              {notice ? (
                <div className={joinClassNames(styles.notice, styles[`notice_${notice.kind}`])} role="status">
                  {notice.text}
                </div>
              ) : canRestoreDirect && primaryProviderNeedsGatewayProxy ? (
                <div className={joinClassNames(styles.notice, styles.notice_info)} role="status">
                  {restoreDirectUnavailableTitle}
                </div>
              ) : null}
            </div>

            <div className={styles.dialogFooter}>
              <button type="button" className={styles.secondaryButton} onClick={handleClose}>
                {t('common.cancel')}
              </button>
              {canRestoreDirect ? (
                <button
                  type="button"
                  className={styles.secondaryButton}
                  disabled={busyAction !== null || primaryProviderNeedsGatewayProxy}
                  title={
                    primaryProviderNeedsGatewayProxy
                      ? restoreDirectUnavailableTitle
                      : t('gateway.proxy.restoreDirectHint')
                  }
                  onClick={handleRestoreDirect}
                >
                  {busyAction === 'restore' ? (
                    <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                  ) : (
                    <RotateCcw size={14} aria-hidden="true" />
                  )}
                  <span>{t('gateway.proxy.restoreDirectButton')}</span>
                </button>
              ) : null}
              {/*
                Aggregate mode is engaged and edited from the gateway settings
                aggregate block; a failover toggle here would either be a no-op
                or silently switch modes, so keep only "restore direct".
              */}
              {!aggregateActive ? (
                <button
                  type="button"
                  className={styles.primaryButton}
                  disabled={busyAction !== null}
                  onClick={handleToggleFailover}
                >
                  {busyAction === 'enableFailover' || busyAction === 'disableFailover' ? (
                    <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                  ) : (
                    <Network size={14} aria-hidden="true" />
                  )}
                  <span>{actionLabel}</span>
                </button>
              ) : null}
            </div>
          </div>
        </div>
      ) : null}
    </span>
  );
};

export default GatewayFailoverButton;
