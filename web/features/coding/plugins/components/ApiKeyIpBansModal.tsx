import React from 'react';
import {
  App,
  AppButton,
  AppInput,
  AppSwitch,
  InputNumber,
  Modal,
  Select,
  Spin,
} from '@/ui';
import { RefreshCw, ShieldCheck } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  addManualPluginIpBan,
  clearPluginIpBans,
  getPluginIpBanPolicy,
  listPluginIpBans,
  savePluginIpBanPolicy,
  unbanPluginIp,
  type GatewayBruteForceConfig,
  type IpBanEntry,
  type IpBanScope,
  type IpBanSource,
} from '@/services';
import {
  DEFAULT_MANUAL_BAN_DURATION_MINUTES,
  GATEWAY_BAN_LIMITS,
  MANUAL_BAN_DURATION_OPTIONS,
  formatBanRemainingDuration,
  formatUnixSecondsToLocalDateTime,
  isValidIntegerInRange,
  manualBanDurationToPayload,
  validateManualBanIp,
} from '../utils/apiKeyAccessHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import modalStyles from './PluginModals.module.less';
import styles from './ApiKeyModals.module.less';

interface ApiKeyIpBansModalProps {
  open: boolean;
  onClose: () => void;
  /** Mirrors the latest list so the page toolbar badge stays in sync. */
  onBansChange?: (bans: IpBanEntry[]) => void;
}

const banRowKey = (entry: IpBanEntry): string => `${entry.source}:${entry.ip}`;

const ApiKeyIpBansModal: React.FC<ApiKeyIpBansModalProps> = ({
  open,
  onClose,
  onBansChange,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const [items, setItems] = React.useState<IpBanEntry[]>([]);
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [unbanningKey, setUnbanningKey] = React.useState<string | null>(null);
  const [clearing, setClearing] = React.useState(false);
  const requestSeqRef = React.useRef(0);

  // Gateway API 401 brute-force policy.
  const [policy, setPolicy] = React.useState<GatewayBruteForceConfig | null>(null);
  const [policyLoading, setPolicyLoading] = React.useState(false);
  const [policyError, setPolicyError] = React.useState<string | null>(null);
  const [policySaving, setPolicySaving] = React.useState(false);
  const [thresholdInput, setThresholdInput] = React.useState<number | null>(
    GATEWAY_BAN_LIMITS.threshold.min,
  );
  const [windowInput, setWindowInput] = React.useState<number | null>(
    GATEWAY_BAN_LIMITS.windowSecs.min,
  );
  const [banMinutesInput, setBanMinutesInput] = React.useState<number | null>(
    GATEWAY_BAN_LIMITS.banMinutes.min,
  );
  const policySeqRef = React.useRef(0);

  // Manual IP ban form.
  const [manualIp, setManualIp] = React.useState('');
  const [manualDuration, setManualDuration] = React.useState<number>(
    DEFAULT_MANUAL_BAN_DURATION_MINUTES,
  );
  const [manualReason, setManualReason] = React.useState('');
  const [manualSaving, setManualSaving] = React.useState(false);
  const [manualError, setManualError] = React.useState<string | null>(null);

  const applyPolicy = React.useCallback((next: GatewayBruteForceConfig) => {
    setPolicy(next);
    setThresholdInput(next.threshold);
    setWindowInput(next.windowSecs);
    setBanMinutesInput(next.banMinutes);
  }, []);

  const loadBans = React.useCallback(async (showLoading: boolean) => {
    const seq = requestSeqRef.current + 1;
    requestSeqRef.current = seq;
    if (showLoading) {
      setLoading(true);
    }
    setLoadError(null);
    try {
      const next = await listPluginIpBans();
      if (requestSeqRef.current !== seq) {
        return;
      }
      setItems(next);
      onBansChange?.(next);
    } catch (error) {
      if (requestSeqRef.current !== seq) {
        return;
      }
      setLoadError(formatPluginError(error));
    } finally {
      if (requestSeqRef.current === seq) {
        setLoading(false);
      }
    }
  }, [onBansChange]);

  const loadPolicy = React.useCallback(async (showLoading: boolean) => {
    const seq = policySeqRef.current + 1;
    policySeqRef.current = seq;
    if (showLoading) {
      setPolicyLoading(true);
    }
    setPolicyError(null);
    try {
      const next = await getPluginIpBanPolicy();
      if (policySeqRef.current !== seq) {
        return;
      }
      applyPolicy(next);
    } catch (error) {
      if (policySeqRef.current !== seq) {
        return;
      }
      setPolicyError(formatPluginError(error));
    } finally {
      if (policySeqRef.current === seq) {
        setPolicyLoading(false);
      }
    }
  }, [applyPolicy]);

  React.useEffect(() => {
    if (!open) {
      requestSeqRef.current += 1;
      policySeqRef.current += 1;
      return;
    }
    setUnbanningKey(null);
    setClearing(false);
    setPolicySaving(false);
    setManualSaving(false);
    setManualError(null);
    setManualIp('');
    setManualReason('');
    setManualDuration(DEFAULT_MANUAL_BAN_DURATION_MINUTES);
    void loadBans(true);
    void loadPolicy(true);
  }, [loadBans, loadPolicy, open]);

  const sourceLabel = (source: IpBanSource): string => {
    switch (source) {
      case 'gateway_api_key':
        return t('plugins.apiKeys.ipBans.sourceGateway');
      case 'panel_login':
        return t('plugins.apiKeys.ipBans.sourcePanel');
      case 'manual':
        return t('plugins.apiKeys.ipBans.sourceManual');
      default:
        return source;
    }
  };

  const sourceTagClass = (source: IpBanSource): string => {
    switch (source) {
      case 'gateway_api_key':
        return styles.banSourceGateway;
      case 'panel_login':
        return styles.banSourcePanel;
      case 'manual':
        return styles.banSourceManual;
      default:
        return styles.banSourceManual;
    }
  };

  const scopeLabel = (scope: IpBanScope): string => {
    switch (scope) {
      case 'panel':
        return t('plugins.apiKeys.ipBans.scopePanel');
      case 'gateway':
        return t('plugins.apiKeys.ipBans.scopeGateway');
      case 'all':
        return t('plugins.apiKeys.ipBans.scopeAll');
      default:
        return t('plugins.apiKeys.ipBans.scopeAll');
    }
  };

  const durationLabel = (minutes: number): string => {
    switch (minutes) {
      case 15:
        return t('plugins.apiKeys.ipBans.duration15m');
      case 60:
        return t('plugins.apiKeys.ipBans.duration1h');
      case 360:
        return t('plugins.apiKeys.ipBans.duration6h');
      case 1440:
        return t('plugins.apiKeys.ipBans.duration24h');
      case 10080:
        return t('plugins.apiKeys.ipBans.duration7d');
      default:
        return t('plugins.apiKeys.ipBans.permanent');
    }
  };

  const durationOptions = MANUAL_BAN_DURATION_OPTIONS.map((minutes) => ({
    value: minutes,
    label: durationLabel(minutes),
  }));

  const handleUnban = async (entry: IpBanEntry) => {
    const key = banRowKey(entry);
    setUnbanningKey(key);
    try {
      const removed = await unbanPluginIp(entry.ip);
      if (removed) {
        message.success(t('plugins.apiKeys.ipBans.unbanSuccess', { ip: entry.ip }));
      } else {
        message.info(t('plugins.apiKeys.ipBans.unbanMissing', { ip: entry.ip }));
      }
      await loadBans(false);
    } catch (error) {
      message.error(
        t('plugins.apiKeys.ipBans.unbanFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setUnbanningKey(null);
    }
  };

  const handleClearAll = async () => {
    setClearing(true);
    try {
      const removed = await clearPluginIpBans();
      if (removed > 0) {
        message.success(t('plugins.apiKeys.ipBans.clearSuccess', { count: removed }));
      } else {
        message.info(t('plugins.apiKeys.ipBans.clearNothing'));
      }
      await loadBans(false);
    } catch (error) {
      message.error(
        t('plugins.apiKeys.ipBans.clearFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setClearing(false);
    }
  };

  const handleTogglePolicy = async (enabled: boolean) => {
    if (!policy) {
      return;
    }
    setPolicySaving(true);
    try {
      const saved = await savePluginIpBanPolicy({ ...policy, enabled });
      applyPolicy(saved);
      message.success(t('plugins.apiKeys.ipBans.gatewaySaved'));
    } catch (error) {
      message.error(
        t('plugins.apiKeys.ipBans.gatewaySaveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setPolicySaving(false);
    }
  };

  const handleSavePolicy = async () => {
    if (!policy) {
      return;
    }
    const nextThreshold = thresholdInput;
    const nextWindow = windowInput;
    const nextBanMinutes = banMinutesInput;
    const thresholdRange = GATEWAY_BAN_LIMITS.threshold;
    const windowRange = GATEWAY_BAN_LIMITS.windowSecs;
    const banRange = GATEWAY_BAN_LIMITS.banMinutes;
    if (
      !isValidIntegerInRange(nextThreshold, thresholdRange.min, thresholdRange.max)
      || !isValidIntegerInRange(nextWindow, windowRange.min, windowRange.max)
      || !isValidIntegerInRange(nextBanMinutes, banRange.min, banRange.max)
    ) {
      message.error(t('plugins.apiKeys.ipBans.gatewayPolicyInvalid'));
      return;
    }
    setPolicySaving(true);
    try {
      const saved = await savePluginIpBanPolicy({
        ...policy,
        threshold: nextThreshold,
        windowSecs: nextWindow,
        banMinutes: nextBanMinutes,
      });
      applyPolicy(saved);
      message.success(t('plugins.apiKeys.ipBans.gatewaySaved'));
    } catch (error) {
      message.error(
        t('plugins.apiKeys.ipBans.gatewaySaveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setPolicySaving(false);
    }
  };

  const handleManualBan = async () => {
    setManualError(null);
    const ipValidation = validateManualBanIp(manualIp);
    if (ipValidation === 'required') {
      setManualError(t('plugins.apiKeys.ipBans.manualIpRequired'));
      return;
    }
    if (ipValidation === 'invalid') {
      setManualError(t('plugins.apiKeys.ipBans.manualIpInvalid'));
      return;
    }
    setManualSaving(true);
    try {
      const entry = await addManualPluginIpBan({
        ip: manualIp.trim(),
        durationMinutes: manualBanDurationToPayload(manualDuration),
        reason: manualReason.trim() || null,
      });
      setManualIp('');
      setManualReason('');
      message.success(t('plugins.apiKeys.ipBans.manualBanSuccess', { ip: entry.ip }));
      await loadBans(false);
    } catch (error) {
      const text = formatPluginError(error);
      if (text.includes('would_lock_out_current_ip')) {
        setManualError(t('plugins.apiKeys.ipBans.manualWouldLockOut'));
      } else {
        setManualError(t('plugins.apiKeys.ipBans.manualBanFailed', { error: text }));
      }
    } finally {
      setManualSaving(false);
    }
  };

  const busy = clearing
    || unbanningKey !== null
    || policySaving
    || manualSaving;
  const refreshing = loading || policyLoading;

  return (
    <Modal
      open={open}
      title={t('plugins.apiKeys.ipBans.title')}
      width={640}
      footer={null}
      onCancel={busy ? undefined : onClose}
      mask={{ closable: !busy }}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        <InlineNotice type="info" title={t('plugins.apiKeys.ipBans.ruleNotice')} />

        <div className={styles.banConfigPanel}>
          <div className={styles.banConfigHeader}>
            <div className={styles.banConfigHeading}>
              <span className={styles.banConfigTitle}>
                {t('plugins.apiKeys.ipBans.gatewayConfigTitle')}
              </span>
              <span className={styles.banConfigHint}>
                {t('plugins.apiKeys.ipBans.gatewayConfigHint')}
              </span>
            </div>
            <AppSwitch
              size="sm"
              checked={Boolean(policy?.enabled)}
              loading={policySaving}
              disabled={!policy || policyLoading || policySaving}
              ariaLabel={t('plugins.apiKeys.ipBans.gatewayConfigTitle')}
              onChange={(checked) => void handleTogglePolicy(checked)}
            />
          </div>

          {policyError ? (
            <InlineNotice
              type="error"
              title={t('plugins.apiKeys.ipBans.gatewayPolicyLoadFailed', { error: policyError })}
              action={(
                <AppButton size="sm" onClick={() => void loadPolicy(true)}>
                  {t('common.retry')}
                </AppButton>
              )}
            />
          ) : null}

          {policyLoading && !policy ? (
            <div className={styles.banLoading}>
              <Spin size="small" />
              <span>{t('common.loading')}</span>
            </div>
          ) : null}

          {policy ? (
            <div className={styles.policyFields}>
              <div className={styles.policyField}>
                <span className={styles.policyFieldLabel}>
                  {t('plugins.apiKeys.ipBans.gatewayThresholdLabel')}
                </span>
                <InputNumber
                  className={styles.policyInput}
                  min={GATEWAY_BAN_LIMITS.threshold.min}
                  max={GATEWAY_BAN_LIMITS.threshold.max}
                  precision={0}
                  controls={false}
                  value={thresholdInput}
                  disabled={policySaving}
                  aria-label={t('plugins.apiKeys.ipBans.gatewayThresholdLabel')}
                  onChange={(value) => setThresholdInput(typeof value === 'number' ? value : null)}
                />
              </div>
              <div className={styles.policyField}>
                <span className={styles.policyFieldLabel}>
                  {t('plugins.apiKeys.ipBans.gatewayWindowLabel')}
                </span>
                <InputNumber
                  className={styles.policyInput}
                  min={GATEWAY_BAN_LIMITS.windowSecs.min}
                  max={GATEWAY_BAN_LIMITS.windowSecs.max}
                  precision={0}
                  controls={false}
                  value={windowInput}
                  disabled={policySaving}
                  aria-label={t('plugins.apiKeys.ipBans.gatewayWindowLabel')}
                  onChange={(value) => setWindowInput(typeof value === 'number' ? value : null)}
                />
              </div>
              <div className={styles.policyField}>
                <span className={styles.policyFieldLabel}>
                  {t('plugins.apiKeys.ipBans.gatewayBanMinutesLabel')}
                </span>
                <InputNumber
                  className={styles.policyInput}
                  min={GATEWAY_BAN_LIMITS.banMinutes.min}
                  max={GATEWAY_BAN_LIMITS.banMinutes.max}
                  precision={0}
                  controls={false}
                  value={banMinutesInput}
                  disabled={policySaving}
                  aria-label={t('plugins.apiKeys.ipBans.gatewayBanMinutesLabel')}
                  onChange={(value) => setBanMinutesInput(typeof value === 'number' ? value : null)}
                />
              </div>
              <AppButton
                size="md"
                variant="default"
                loading={policySaving}
                disabled={policySaving || policyLoading}
                onClick={() => void handleSavePolicy()}
              >
                {t('plugins.apiKeys.ipBans.saveGatewayThresholds')}
              </AppButton>
            </div>
          ) : null}
        </div>

        <div className={styles.banConfigPanel}>
          <span className={styles.banConfigTitle}>
            {t('plugins.apiKeys.ipBans.manualTitle')}
          </span>
          <div className={styles.manualFields}>
            <AppInput
              size="md"
              block
              value={manualIp}
              placeholder={t('plugins.apiKeys.ipBans.manualIpPlaceholder')}
              aria-label={t('plugins.apiKeys.ipBans.manualIpPlaceholder')}
              disabled={manualSaving}
              onChange={(event) => {
                setManualIp(event.target.value);
                if (manualError) {
                  setManualError(null);
                }
              }}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault();
                  void handleManualBan();
                }
              }}
            />
            <Select
              className={styles.manualDurationSelect}
              value={manualDuration}
              disabled={manualSaving}
              aria-label={t('plugins.apiKeys.ipBans.manualDurationLabel')}
              onChange={(value: number) => setManualDuration(value)}
              options={durationOptions}
            />
            <AppInput
              size="md"
              block
              value={manualReason}
              placeholder={t('plugins.apiKeys.ipBans.manualReasonPlaceholder')}
              aria-label={t('plugins.apiKeys.ipBans.manualReasonPlaceholder')}
              disabled={manualSaving}
              onChange={(event) => setManualReason(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') {
                  event.preventDefault();
                  void handleManualBan();
                }
              }}
            />
            <AppButton
              size="md"
              variant="primary"
              loading={manualSaving}
              disabled={manualSaving}
              onClick={() => void handleManualBan()}
            >
              {t('plugins.apiKeys.ipBans.manualBan')}
            </AppButton>
          </div>
          {manualError ? (
            <InlineNotice
              type="error"
              title={manualError}
              closable
              onClose={() => setManualError(null)}
            />
          ) : null}
        </div>

        <div className={styles.banToolbar}>
          <span className={styles.banSummary}>
            {t('plugins.apiKeys.ipBans.summary', { count: items.length })}
          </span>
          <div className={styles.banToolbarActions}>
            <AppButton
              size="sm"
              variant="default"
              icon={<RefreshCw size={13} aria-hidden="true" />}
              loading={refreshing}
              disabled={clearing || policySaving || manualSaving}
              onClick={() => {
                void loadBans(true);
                void loadPolicy(true);
              }}
            >
              {t('plugins.apiKeys.ipBans.refresh')}
            </AppButton>
            <AppButton
              size="sm"
              variant="danger"
              loading={clearing}
              disabled={items.length === 0 || refreshing || unbanningKey !== null}
              onClick={() => void handleClearAll()}
            >
              {t('plugins.apiKeys.ipBans.clearAll')}
            </AppButton>
          </div>
        </div>

        {loadError ? (
          <InlineNotice
            type="error"
            title={t('plugins.apiKeys.ipBans.loadFailed', { error: loadError })}
            action={(
              <AppButton size="sm" onClick={() => void loadBans(true)}>
                {t('common.retry')}
              </AppButton>
            )}
          />
        ) : null}

        {loading && items.length === 0 && !loadError ? (
          <div className={styles.banLoading}>
            <Spin size="small" />
            <span>{t('common.loading')}</span>
          </div>
        ) : null}

        {!loading && !loadError && items.length === 0 ? (
          <div className={styles.banEmpty}>
            <ShieldCheck size={20} aria-hidden="true" />
            <span>{t('plugins.apiKeys.ipBans.empty')}</span>
          </div>
        ) : null}

        {items.length > 0 ? (
          <div className={styles.banList}>
            {items.map((entry) => {
              const key = banRowKey(entry);
              const reason = entry.reason?.trim();
              const isPermanent = Boolean(entry.permanent) || entry.remainingSecs == null;
              return (
                <div key={key} className={styles.banRow}>
                  <div className={styles.banRowMain}>
                    <code className={styles.banIp}>{entry.ip}</code>
                    <span className={`${styles.banSourceTag} ${sourceTagClass(entry.source)}`}>
                      {sourceLabel(entry.source)}
                    </span>
                    <span className={styles.banScopeTag}>{scopeLabel(entry.scope)}</span>
                    <span className={styles.banRemaining}>
                      {isPermanent
                        ? t('plugins.apiKeys.ipBans.permanent')
                        : t('plugins.apiKeys.ipBans.remaining', {
                            duration: formatBanRemainingDuration(entry.remainingSecs ?? 0, t),
                          })}
                    </span>
                  </div>
                  <div className={styles.banRowMeta}>
                    {reason ? (
                      <span className={styles.banReason} title={reason}>
                        {t('plugins.apiKeys.ipBans.reasonLabel', { reason })}
                      </span>
                    ) : null}
                    <span>
                      {t('plugins.apiKeys.ipBans.failureCount', {
                        count: entry.failureCount,
                      })}
                    </span>
                    <span>
                      {t('plugins.apiKeys.ipBans.bannedAt', {
                        time: formatUnixSecondsToLocalDateTime(entry.bannedAt),
                      })}
                    </span>
                  </div>
                  <AppButton
                    className={styles.banUnbanButton}
                    size="sm"
                    variant="default"
                    loading={unbanningKey === key}
                    disabled={clearing || (unbanningKey !== null && unbanningKey !== key)}
                    onClick={() => void handleUnban(entry)}
                  >
                    {t('plugins.apiKeys.ipBans.unban')}
                  </AppButton>
                </div>
              );
            })}
          </div>
        ) : null}

        <div className={modalStyles.footerActions}>
          <AppButton
            size="lg"
            variant="primary"
            disabled={busy}
            onClick={onClose}
          >
            {t('common.close')}
          </AppButton>
        </div>
      </div>
    </Modal>
  );
};

export default ApiKeyIpBansModal;
