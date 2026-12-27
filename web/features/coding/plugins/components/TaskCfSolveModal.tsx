import React from 'react';
import { App, AppSwitch, Input, InputNumber, Modal } from '@/ui';
import { Loader2, Save, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  getPluginTaskCaptchaSettings,
  savePluginTaskCaptchaSettings,
  testPluginTaskCaptchaSettings,
  type PluginTaskCaptchaSettings,
  type PluginTaskCaptchaSettingsPatch,
  type PluginTaskCaptchaTestResult,
  type ProxySelection,
} from '@/services';
import { useProxyProfiles } from '@/features/settings/hooks/useProxyProfiles';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  CAPTCHA_PROXY_MODES,
  CAPTCHA_PROXY_PROTOCOLS,
  buildCaptchaProxyPatchSelection,
  filterCaptchaProxyProfiles,
  isCaptchaProxySelectionValid,
  normalizeCaptchaProxySelection,
} from '../utils/captchaProxyHelpers';
import {
  buildCaptchaDraftFeedbackKey,
  isCaptchaApiKeyMissing,
} from '../utils/captchaSettingsHelpers';
import ChannelProxySelect from './ChannelProxySelect';
import styles from './TaskOverlays.module.less';

const DEFAULT_TIMEOUT_SECS = 60;
const MIN_TIMEOUT_SECS = 10;
const MAX_TIMEOUT_SECS = 180;
const HTTP_URL_PATTERN = /^https?:\/\/[^\s/]+/i;

interface TaskCfSolveModalProps {
  open: boolean;
  onClose: () => void;
  onSaved?: (settings: PluginTaskCaptchaSettings) => void;
}

/**
 * Global Cloudflare auto-solve settings modal: service address, API token,
 * timeout and outbound proxy shared by every task that declares `tasks:captcha`.
 * The proxy is picked from the app proxy pool (HTTP/HTTPS only).
 */
const TaskCfSolveModal: React.FC<TaskCfSolveModalProps> = ({ open, onClose, onSaved }) => {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const [enabled, setEnabled] = React.useState(false);
  const [baseUrl, setBaseUrl] = React.useState('');
  const [apiKey, setApiKey] = React.useState('');
  const [clearApiKey, setClearApiKey] = React.useState(false);
  const [hasApiKey, setHasApiKey] = React.useState(false);
  const [timeoutSecs, setTimeoutSecs] = React.useState<number | null>(DEFAULT_TIMEOUT_SECS);
  const [proxySelection, setProxySelection] = React.useState<ProxySelection>({ mode: 'inherit' });
  const {
    profiles: proxyProfiles,
    loading: proxyProfilesLoading,
    loadFailed: proxyProfilesLoadFailed,
  } = useProxyProfiles(open);
  const availableProxyProfiles = React.useMemo(
    () => filterCaptchaProxyProfiles(proxyProfiles),
    [proxyProfiles],
  );
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [saveError, setSaveError] = React.useState<string | null>(null);
  const [testing, setTesting] = React.useState(false);
  const [testResult, setTestResult] = React.useState<PluginTaskCaptchaTestResult | null>(null);

  const draftFeedbackKey = React.useMemo(
    () => buildCaptchaDraftFeedbackKey({
      enabled,
      baseUrl,
      apiKey,
      clearApiKey,
      timeoutSecs,
      proxySelection,
    }),
    [apiKey, baseUrl, clearApiKey, enabled, proxySelection, timeoutSecs],
  );
  // Always reflects the latest rendered draft so async handlers can tell
  // whether the draft changed while their request was in flight.
  const currentDraftFeedbackKeyRef = React.useRef(draftFeedbackKey);
  currentDraftFeedbackKeyRef.current = draftFeedbackKey;
  const lastDraftFeedbackKeyRef = React.useRef(draftFeedbackKey);

  // Editing any draft field always invalidates the previous test result and
  // save error. A result that arrives after the draft changed is discarded by
  // the request handlers below, so the same draft is never cleared spuriously.
  React.useEffect(() => {
    if (lastDraftFeedbackKeyRef.current === draftFeedbackKey) {
      return;
    }
    lastDraftFeedbackKeyRef.current = draftFeedbackKey;
    setTestResult(null);
    setSaveError(null);
  }, [draftFeedbackKey]);

  const resetDraft = React.useCallback(() => {
    setEnabled(false);
    setBaseUrl('');
    setApiKey('');
    setClearApiKey(false);
    setHasApiKey(false);
    setTimeoutSecs(DEFAULT_TIMEOUT_SECS);
    setProxySelection({ mode: 'inherit' });
  }, []);

  const loadSettings = React.useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const settings = await getPluginTaskCaptchaSettings();
      setEnabled(settings.enabled);
      setBaseUrl(settings.baseUrl ?? '');
      setHasApiKey(Boolean(settings.hasApiKey));
      setTimeoutSecs(settings.timeoutSecs ?? DEFAULT_TIMEOUT_SECS);
      setProxySelection(normalizeCaptchaProxySelection(settings.proxySelection));
      setApiKey('');
      setClearApiKey(false);
      setTestResult(null);
      setSaveError(null);
    } catch (error) {
      setLoadError(formatPluginError(error));
    } finally {
      setLoading(false);
    }
  }, []);

  React.useEffect(() => {
    if (!open) {
      resetDraft();
      setTestResult(null);
      setSaveError(null);
      setLoadError(null);
      return;
    }
    setTestResult(null);
    setSaveError(null);
    void loadSettings();
  }, [loadSettings, open, resetDraft]);

  const validationMessages = React.useMemo(() => {
    if (loading || loadError) return [];
    const messages: string[] = [];
    const trimmedBaseUrl = baseUrl.trim();
    if (!trimmedBaseUrl) {
      messages.push(t('plugins.tasks.captcha.baseUrlRequired'));
    } else if (!HTTP_URL_PATTERN.test(trimmedBaseUrl)) {
      messages.push(t('plugins.tasks.captcha.baseUrlInvalid'));
    }
    if (isCaptchaApiKeyMissing({
      enabled,
      hasSavedApiKey: hasApiKey,
      apiKeyInput: apiKey,
      clearSavedApiKey: clearApiKey,
    })) {
      messages.push(t('plugins.tasks.captcha.apiKeyRequired'));
    }
    if (
      typeof timeoutSecs !== 'number'
      || !Number.isInteger(timeoutSecs)
      || timeoutSecs < MIN_TIMEOUT_SECS
      || timeoutSecs > MAX_TIMEOUT_SECS
    ) {
      messages.push(t('plugins.tasks.captcha.timeoutInvalid'));
    }
    if (
      !proxyProfilesLoading
      && !isCaptchaProxySelectionValid(proxySelection, availableProxyProfiles)
    ) {
      messages.push(t('plugins.tasks.captcha.proxyProfileRequired'));
    }
    return messages;
  }, [
    apiKey,
    availableProxyProfiles,
    baseUrl,
    clearApiKey,
    enabled,
    hasApiKey,
    loadError,
    loading,
    proxyProfilesLoading,
    proxySelection,
    t,
    timeoutSecs,
  ]);

  const buildPatch = (): PluginTaskCaptchaSettingsPatch => {
    const patch: PluginTaskCaptchaSettingsPatch = {
      enabled,
      baseUrl: baseUrl.trim(),
      timeoutSecs: timeoutSecs ?? DEFAULT_TIMEOUT_SECS,
      proxySelection: buildCaptchaProxyPatchSelection(proxySelection),
    };
    const trimmedApiKey = apiKey.trim();
    if (trimmedApiKey) {
      patch.apiKey = trimmedApiKey;
    } else if (clearApiKey) {
      patch.clearApiKey = true;
    }
    return patch;
  };

  const captchaErrorTitle = (errorCode: string): string | null => {
    switch (errorCode) {
      case 'ERROR_KEY_DOES_NOT_EXIST':
        return t('plugins.tasks.captcha.errors.keyDoesNotExist');
      case 'ERROR_KEY_DENIED_ACCESS':
        return t('plugins.tasks.captcha.errors.keyDeniedAccess');
      case 'ERROR_ACCOUNT_EXPIRED':
        return t('plugins.tasks.captcha.errors.accountExpired');
      case 'ERROR_ZERO_BALANCE':
        return t('plugins.tasks.captcha.errors.zeroBalance');
      case 'ERROR_DAILY_LIMIT':
        return t('plugins.tasks.captcha.errors.dailyLimit');
      case 'ERROR_RATE_LIMIT':
        return t('plugins.tasks.captcha.errors.rateLimit');
      case 'ERROR_CONCURRENCY_LIMIT':
        return t('plugins.tasks.captcha.errors.concurrencyLimit');
      case 'ERROR_NO_SLOT_AVAILABLE':
        return t('plugins.tasks.captcha.errors.noSlotAvailable');
      case 'ERROR_SERVICE_UNAVAILABLE':
        return t('plugins.tasks.captcha.errors.serviceUnavailable');
      case 'ERROR_WRONG_PAGEURL':
        return t('plugins.tasks.captcha.errors.wrongPageUrl');
      case 'ERROR_WRONG_CAPTCHA_ID':
        return t('plugins.tasks.captcha.errors.wrongCaptchaId');
      case 'ERROR_PROXY_REQUIRED':
        return t('plugins.tasks.captcha.errors.proxyRequired');
      case 'ERROR_CF_CLEARANCE_FAILED':
        return t('plugins.tasks.captcha.errors.cfClearanceFailed');
      case 'ERROR_TIMEOUT':
        return t('plugins.tasks.captcha.errors.timeout');
      case 'ERROR_CAPTCHA_UNSOLVABLE':
        return t('plugins.tasks.captcha.errors.captchaUnsolvable');
      default:
        return null;
    }
  };

  const handleTest = async () => {
    if (testing || saving || validationMessages.length > 0) return;
    const requestDraftKey = currentDraftFeedbackKeyRef.current;
    setTesting(true);
    setTestResult(null);
    try {
      const result = await testPluginTaskCaptchaSettings(buildPatch());
      if (requestDraftKey !== currentDraftFeedbackKeyRef.current) {
        return;
      }
      setTestResult(result);
    } catch (error) {
      if (requestDraftKey !== currentDraftFeedbackKeyRef.current) {
        return;
      }
      setTestResult({ ok: false, errorCode: null, message: formatPluginError(error), balance: null });
    } finally {
      setTesting(false);
    }
  };

  const handleSave = async () => {
    if (saving || testing || validationMessages.length > 0) return;
    const requestDraftKey = currentDraftFeedbackKeyRef.current;
    setSaving(true);
    setSaveError(null);
    try {
      const saved = await savePluginTaskCaptchaSettings(buildPatch());
      message.success(t('plugins.tasks.captcha.saveSuccess'));
      onSaved?.(saved);
      onClose();
    } catch (error) {
      if (requestDraftKey !== currentDraftFeedbackKeyRef.current) {
        return;
      }
      setSaveError(t('plugins.tasks.captcha.saveFailed', { error: formatPluginError(error) }));
    } finally {
      setSaving(false);
    }
  };

  const renderTestResult = () => {
    if (!testResult) return null;
    if (!testResult.ok) {
      const mappedTitle = testResult.errorCode ? captchaErrorTitle(testResult.errorCode) : null;
      const message = (testResult.message ?? '').trim();
      const title = mappedTitle ?? (message || t('plugins.tasks.captcha.testFailed'));
      const description = mappedTitle && message && message !== mappedTitle ? message : undefined;
      return <InlineNotice type="error" title={title} description={description} />;
    }
    const parts: string[] = [];
    const balance = testResult.balance;
    if (balance) {
      if (balance.balance !== null && balance.balance !== undefined) {
        parts.push(t('plugins.tasks.captcha.balance', { balance: String(balance.balance) }));
      }
      if (
        balance.dailyLimit !== null && balance.dailyLimit !== undefined
        && balance.dailyUsed !== null && balance.dailyUsed !== undefined
      ) {
        parts.push(t('plugins.tasks.captcha.dailyUsage', {
          used: String(balance.dailyUsed),
          limit: String(balance.dailyLimit),
        }));
      }
    }
    return (
      <InlineNotice
        type="success"
        title={t('plugins.tasks.captcha.testSuccess')}
        description={parts.length > 0 ? parts.join(' · ') : undefined}
      />
    );
  };

  const busy = saving || testing;
  const proxySelectionPending = proxySelection.mode === 'profile' && proxyProfilesLoading;
  const blocked = loading
    || Boolean(loadError)
    || proxySelectionPending
    || validationMessages.length > 0;

  return (
    <Modal
      open={open}
      onCancel={onClose}
      rootClassName={`${styles.modalRoot} ${styles.captchaModal}`}
      title={t('plugins.tasks.captcha.title')}
      closable={!saving}
      mask={{ closable: !saving }}
      footer={(
        <div className={styles.footerActions}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={busy || blocked}
            onClick={() => void handleTest()}
          >
            {testing ? (
              <Loader2 size={14} className={styles.spin} aria-hidden="true" />
            ) : null}
            <span>{testing
              ? t('plugins.tasks.captcha.testing')
              : t('plugins.tasks.captcha.test')}</span>
          </button>
          <button
            type="button"
            className={styles.actionButton}
            onClick={onClose}
            disabled={saving}
          >
            <X size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.captcha.cancel')}</span>
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={() => void handleSave()}
            disabled={busy || blocked}
          >
            <Save size={14} aria-hidden="true" />
            <span>{saving
              ? t('plugins.tasks.captcha.saving')
              : t('plugins.tasks.captcha.save')}</span>
          </button>
        </div>
      )}
    >
      <div className={styles.captchaBody}>
        {loading ? (
          <InlineNotice type="info" title={t('plugins.tasks.captcha.loading')} />
        ) : null}
        {loadError ? (
          <InlineNotice
            type="error"
            title={t('plugins.tasks.captcha.loadFailed', { error: loadError })}
            action={(
              <button
                type="button"
                className={styles.textButton}
                onClick={() => void loadSettings()}
              >
                {t('plugins.tasks.captcha.retry')}
              </button>
            )}
          />
        ) : null}
        {saveError ? <InlineNotice type="error" title={saveError} /> : null}
        {!loading && !loadError ? (
          <>
            {validationMessages.map((validationMessage) => (
              <InlineNotice key={validationMessage} type="warning" title={validationMessage} />
            ))}
            <section className={styles.sectionCard}>
              <h3 className={styles.sectionTitle}>
                {t('plugins.tasks.captcha.serviceSection')}
              </h3>
              <div className={styles.formRow}>
                <span className={styles.formLabel}>{t('plugins.tasks.captcha.enabled')}</span>
                <div className={styles.formControlStack}>
                  <span className={styles.inlineSwitchRow}>
                    <AppSwitch
                      size="md"
                      checked={enabled}
                      disabled={saving}
                      ariaLabel={t('plugins.tasks.captcha.enabled')}
                      onChange={setEnabled}
                    />
                  </span>
                  <span className={styles.formHelper}>
                    {t('plugins.tasks.captcha.enabledHint')}
                  </span>
                </div>
              </div>
              <div className={styles.formRow}>
                <span className={styles.formLabel}>{t('plugins.tasks.captcha.baseUrl')}</span>
                <div className={styles.formControlStack}>
                  <Input
                    size="small"
                    value={baseUrl}
                    placeholder={t('plugins.tasks.captcha.baseUrlPlaceholder')}
                    onChange={(event) => setBaseUrl(event.target.value)}
                  />
                  <span className={styles.formHelper}>
                    {t('plugins.tasks.captcha.baseUrlHint')}
                  </span>
                </div>
              </div>
              <div className={styles.formRow}>
                <span className={styles.formLabel}>{t('plugins.tasks.captcha.apiKey')}</span>
                <div className={styles.formControlStack}>
                  <Input.Password
                    size="small"
                    value={apiKey}
                    placeholder={hasApiKey && !clearApiKey
                      ? t('plugins.tasks.captcha.apiKeySavedPlaceholder')
                      : t('plugins.tasks.captcha.apiKeyPlaceholder')}
                    onChange={(event) => {
                      setApiKey(event.target.value);
                      if (event.target.value) setClearApiKey(false);
                    }}
                  />
                  {hasApiKey || clearApiKey ? (
                    <div className={styles.secretRow}>
                      <button
                        type="button"
                        className={styles.textButton}
                        disabled={saving}
                        onClick={() => setClearApiKey((current) => !current)}
                      >
                        {clearApiKey
                          ? t('plugins.tasks.captcha.undoClearSecret')
                          : t('plugins.tasks.captcha.clearSecret')}
                      </button>
                      {clearApiKey ? (
                        <span className={styles.secretClearedHint}>
                          {t('plugins.tasks.captcha.secretClearedHint')}
                        </span>
                      ) : null}
                    </div>
                  ) : null}
                  <span className={styles.formHelper}>
                    {t('plugins.tasks.captcha.apiKeyHint')}
                  </span>
                </div>
              </div>
              <div className={styles.formRow}>
                <span className={styles.formLabel}>{t('plugins.tasks.captcha.timeout')}</span>
                <div className={styles.formControlStack}>
                  <InputNumber
                    className={styles.numberInput}
                    min={MIN_TIMEOUT_SECS}
                    max={MAX_TIMEOUT_SECS}
                    precision={0}
                    value={timeoutSecs}
                    suffix={t('plugins.tasks.captcha.timeoutUnit')}
                    onChange={(value) => setTimeoutSecs(typeof value === 'number' ? value : null)}
                  />
                  <span className={styles.formHelper}>
                    {t('plugins.tasks.captcha.timeoutHint')}
                  </span>
                </div>
              </div>
              <div className={styles.formRow}>
                <span className={styles.formLabel}>{t('plugins.tasks.captcha.proxy')}</span>
                <div className={styles.formControlStack}>
                  <ChannelProxySelect
                    context="task-captcha"
                    value={proxySelection}
                    onChange={setProxySelection}
                    disabled={saving}
                    profiles={proxyProfiles}
                    profilesLoading={proxyProfilesLoading}
                    profilesLoadFailed={proxyProfilesLoadFailed}
                    allowedModes={CAPTCHA_PROXY_MODES}
                    allowedProtocols={CAPTCHA_PROXY_PROTOCOLS}
                  />
                  <span className={styles.formHelper}>
                    {t('plugins.tasks.captcha.proxyHint')}
                  </span>
                </div>
              </div>
            </section>
            {renderTestResult()}
          </>
        ) : null}
      </div>
    </Modal>
  );
};

export default TaskCfSolveModal;
