import React from 'react';
import { useTranslation } from 'react-i18next';
import {
  AppButton,
  AppIconButton,
  AppInput,
  AppSwitch,
  InlineNotice,
  Select,
} from '@/ui';
import { Check, Copy, Plus, RefreshCw, Trash2 } from 'lucide-react';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  PanelSecurityError,
  getPanelSecurityConfig,
  savePanelEntry,
  savePanelIpWhitelist,
  type PanelIpWhitelistRule,
  type PanelIpWhitelistScope,
  type PanelSecurityConfigResponse,
} from '@/services/panelSecurityApi';
import {
  addIpWhitelistRule,
  buildPanelEntryPreviewUrl,
  generateRandomPanelEntryPath,
  normalizePanelEntryPath,
  removeIpWhitelistRule,
  validatePanelEntryPath,
  type PanelEntryValidationError,
} from './panelSecurityHelpers';
import styles from './PanelSecuritySection.module.less';

type FeedbackNotice = { type: 'success' | 'error'; message: string };

const formatPanelError = (error: unknown, fallback: string): string => {
  if (error instanceof PanelSecurityError) {
    return error.message || fallback;
  }
  if (error instanceof Error) {
    return error.message || fallback;
  }
  return typeof error === 'string' && error ? error : fallback;
};

/**
 * Settings -> Security "Panel & access security" block, server mode only.
 *
 * Hosts the global IP allowlist and the dedicated panel entry path. Desktop
 * builds never render this section.
 */
const PanelSecuritySection: React.FC = () => {
  const { t } = useTranslation();
  const runtimeMode = useRuntimeStore((state) => state.runtimeMode);

  const [config, setConfig] = React.useState<PanelSecurityConfigResponse | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const loadSeqRef = React.useRef(0);

  // IP allowlist draft: explicit save keeps half-finished rules from being
  // persisted and triggering the server's lock-out guard.
  const [whitelistEnabled, setWhitelistEnabled] = React.useState(false);
  const [exemptLoopback, setExemptLoopback] = React.useState(true);
  const [whitelistScope, setWhitelistScope] = React.useState<PanelIpWhitelistScope>('all');
  const [rules, setRules] = React.useState<PanelIpWhitelistRule[]>([]);
  const [ruleCidrInput, setRuleCidrInput] = React.useState('');
  const [ruleRemarkInput, setRuleRemarkInput] = React.useState('');
  const [ruleError, setRuleError] = React.useState<string | null>(null);
  const [whitelistSaving, setWhitelistSaving] = React.useState(false);
  const [whitelistNotice, setWhitelistNotice] = React.useState<FeedbackNotice | null>(null);

  // Panel entry draft.
  const [entryEnabled, setEntryEnabled] = React.useState(false);
  const [entryPathInput, setEntryPathInput] = React.useState('');
  const [entryError, setEntryError] = React.useState<string | null>(null);
  const [entrySaving, setEntrySaving] = React.useState(false);
  const [entryNotice, setEntryNotice] = React.useState<FeedbackNotice | null>(null);
  const [previewCopied, setPreviewCopied] = React.useState(false);
  const copyTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);

  const applyConfig = React.useCallback((next: PanelSecurityConfigResponse) => {
    setConfig(next);
    setWhitelistEnabled(next.ipWhitelist.enabled);
    setExemptLoopback(next.ipWhitelist.exemptLoopback);
    setWhitelistScope(next.ipWhitelist.scope);
    setRules([...(next.ipWhitelist.rules ?? [])]);
    setEntryEnabled(next.panelEntry.enabled);
    setEntryPathInput(next.panelEntry.entryPath ?? '');
  }, []);

  const loadConfig = React.useCallback(async () => {
    const seq = ++loadSeqRef.current;
    setLoading(true);
    setLoadError(null);
    try {
      const next = await getPanelSecurityConfig();
      if (loadSeqRef.current !== seq) {
        return;
      }
      applyConfig(next);
    } catch (error) {
      if (loadSeqRef.current !== seq) {
        return;
      }
      setLoadError(formatPanelError(error, ''));
    } finally {
      if (loadSeqRef.current === seq) {
        setLoading(false);
      }
    }
  }, [applyConfig]);

  React.useEffect(() => {
    if (runtimeMode !== 'server') {
      return undefined;
    }
    void loadConfig();
    return () => {
      loadSeqRef.current += 1;
    };
  }, [runtimeMode, loadConfig]);

  React.useEffect(() => () => {
    if (copyTimerRef.current) {
      clearTimeout(copyTimerRef.current);
    }
  }, []);

  if (runtimeMode !== 'server') {
    return null;
  }

  const currentIp = config?.currentIp?.trim() ?? '';
  const trustedProxiesConfigured = config?.trustedProxiesConfigured ?? true;
  const normalizedEntryPath = normalizePanelEntryPath(entryPathInput);
  const entryValidationError = validatePanelEntryPath(entryPathInput);
  const entryPreviewUrl = entryValidationError === null
    ? buildPanelEntryPreviewUrl(
        typeof window !== 'undefined' ? window.location.origin : '',
        normalizedEntryPath,
      )
    : '';

  const panelEntryValidationMessage = (error: PanelEntryValidationError): string => {
    switch (error) {
      case 'empty':
        return t('auth.security.panelEntry.emptyPath');
      case 'invalid_format':
        return t('auth.security.panelEntry.invalidFormat');
      case 'reserved':
        return t('auth.security.panelEntry.reservedPath');
    }
  };

  const renderStatusPill = (enabled: boolean, disabledByEnv: boolean) => {
    if (disabledByEnv) {
      return (
        <span className={`${styles.statusPill} ${styles.statusPillWarning}`}>
          {t('auth.security.statusDisabledByEnv')}
        </span>
      );
    }
    if (enabled) {
      return (
        <span className={`${styles.statusPill} ${styles.statusPillEnabled}`}>
          {t('auth.security.statusEnabled')}
        </span>
      );
    }
    return (
      <span className={`${styles.statusPill} ${styles.statusPillOff}`}>
        {t('auth.security.statusDisabled')}
      </span>
    );
  };

  const handleAddRule = () => {
    setRuleError(null);
    const trimmedCidr = ruleCidrInput.trim();
    if (!trimmedCidr) {
      setRuleError(t('auth.security.ipWhitelist.ruleCidrRequired'));
      return;
    }
    const nextRules = addIpWhitelistRule(rules, trimmedCidr, ruleRemarkInput);
    if (nextRules.length === rules.length) {
      setRuleError(t('auth.security.ipWhitelist.ruleDuplicate'));
      return;
    }
    setRules(nextRules);
    setRuleCidrInput('');
    setRuleRemarkInput('');
  };

  const handleAddCurrentIp = () => {
    if (!currentIp) {
      return;
    }
    setRuleError(null);
    setRules((previousRules) => addIpWhitelistRule(previousRules, currentIp, ''));
  };

  const handleRemoveRule = (cidr: string) => {
    setRuleError(null);
    setRules((previousRules) => removeIpWhitelistRule(previousRules, cidr));
  };

  const handleSaveWhitelist = async () => {
    setWhitelistNotice(null);
    setRuleError(null);
    setWhitelistSaving(true);
    try {
      const next = await savePanelIpWhitelist({
        enabled: whitelistEnabled,
        exemptLoopback,
        scope: whitelistScope,
        rules,
      });
      applyConfig(next);
      setWhitelistNotice({ type: 'success', message: t('auth.security.ipWhitelist.saved') });
    } catch (error) {
      if (error instanceof PanelSecurityError && error.code === 'would_lock_out_current_ip') {
        setWhitelistNotice({
          type: 'error',
          message: t('auth.security.ipWhitelist.wouldLockOut'),
        });
      } else {
        setWhitelistNotice({
          type: 'error',
          message: formatPanelError(error, t('auth.security.saveFailed')),
        });
      }
    } finally {
      setWhitelistSaving(false);
    }
  };

  const handleGenerateEntry = () => {
    setEntryPathInput(generateRandomPanelEntryPath(16));
    setEntryError(null);
    setEntryNotice(null);
  };

  const handleSaveEntry = async () => {
    setEntryNotice(null);
    const normalized = normalizePanelEntryPath(entryPathInput);
    const validation = validatePanelEntryPath(entryPathInput);
    if (entryEnabled || normalized) {
      if (validation) {
        setEntryError(panelEntryValidationMessage(validation));
        return;
      }
    }
    setEntryError(null);
    setEntrySaving(true);
    try {
      const next = await savePanelEntry({
        enabled: entryEnabled,
        entryPath: normalized,
      });
      applyConfig(next);
      setEntryNotice({ type: 'success', message: t('auth.security.panelEntry.saved') });
    } catch (error) {
      setEntryNotice({
        type: 'error',
        message: formatPanelError(error, t('auth.security.saveFailed')),
      });
    } finally {
      setEntrySaving(false);
    }
  };

  const handleCopyPreview = async () => {
    if (!entryPreviewUrl) {
      return;
    }
    try {
      await copyTextToClipboard(entryPreviewUrl);
      setPreviewCopied(true);
      if (copyTimerRef.current) {
        clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = setTimeout(() => setPreviewCopied(false), 2000);
    } catch (error) {
      setEntryNotice({
        type: 'error',
        message: formatPanelError(error, t('auth.security.panelEntry.copyFailed')),
      });
    }
  };

  const refreshButton = (
    <AppIconButton
      size="sm"
      variant="ghost"
      icon={<RefreshCw size={13} aria-hidden="true" />}
      title={t('auth.security.refresh')}
      loading={loading}
      disabled={loading || whitelistSaving || entrySaving}
      onClick={() => void loadConfig()}
    />
  );

  return (
    <div className={styles.section}>
      <div className={styles.sectionHeader}>
        <div className={styles.sectionHeading}>
          <span className={styles.sectionTitle}>{t('auth.security.title')}</span>
          <span className={styles.sectionSubtitle}>{t('auth.security.subtitle')}</span>
        </div>
      </div>

      {loadError ? (
        <InlineNotice
          type="error"
          title={t('auth.security.loadFailed', { error: loadError })}
          action={(
            <AppButton size="sm" onClick={() => void loadConfig()}>
              {t('auth.security.loadRetry')}
            </AppButton>
          )}
        />
      ) : null}

      {!config ? (
        <div className={styles.loadingState}>
          {loading || !loadError ? t('common.loading') : null}
        </div>
      ) : (
        <>
          <div className={styles.block}>
            <div className={styles.blockHeader}>
              <div className={styles.blockHeading}>
                <span className={styles.blockTitle}>{t('auth.security.ipWhitelist.title')}</span>
                {renderStatusPill(
                  config.ipWhitelist.enabled,
                  config.ipWhitelist.disabledByEnv,
                )}
              </div>
              {refreshButton}
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  {t('auth.security.ipWhitelist.enableLabel')}
                </span>
                <span className={styles.hint}>{t('auth.security.ipWhitelist.enableHint')}</span>
              </div>
              <AppSwitch
                checked={whitelistEnabled}
                ariaLabel={t('auth.security.ipWhitelist.enableLabel')}
                disabled={whitelistSaving}
                onChange={setWhitelistEnabled}
              />
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  {t('auth.security.ipWhitelist.exemptLoopbackLabel')}
                </span>
                <span className={styles.hint}>
                  {t('auth.security.ipWhitelist.exemptLoopbackHint')}
                </span>
              </div>
              <AppSwitch
                checked={exemptLoopback}
                ariaLabel={t('auth.security.ipWhitelist.exemptLoopbackLabel')}
                disabled={whitelistSaving}
                onChange={setExemptLoopback}
              />
            </div>

            {whitelistEnabled && !trustedProxiesConfigured ? (
              <InlineNotice
                type="warning"
                title={t('auth.security.ipWhitelist.trustedProxiesNotConfigured')}
              />
            ) : null}

            <div className={styles.scopeRow}>
              <span className={styles.settingLabel}>
                {t('auth.security.ipWhitelist.scopeLabel')}
              </span>
              <Select
                className={styles.scopeSelect}
                value={whitelistScope}
                disabled={whitelistSaving}
                aria-label={t('auth.security.ipWhitelist.scopeLabel')}
                onChange={(value: PanelIpWhitelistScope) => setWhitelistScope(value)}
                options={[
                  { value: 'all', label: t('auth.security.ipWhitelist.scopeAll') },
                  { value: 'panel', label: t('auth.security.ipWhitelist.scopePanel') },
                  { value: 'gateway', label: t('auth.security.ipWhitelist.scopeGateway') },
                ]}
              />
            </div>

            <div className={styles.ruleSection}>
              <div className={styles.ruleHeader}>
                <span className={styles.settingLabel}>
                  {t('auth.security.ipWhitelist.rulesTitle')}
                </span>
                <div className={styles.currentIpGroup}>
                  <span>
                    {t('auth.security.ipWhitelist.currentIp')}{' '}
                    <code className={styles.monoCode}>{currentIp || '-'}</code>
                  </span>
                  <AppButton
                    size="sm"
                    variant="default"
                    icon={<Plus size={13} aria-hidden="true" />}
                    disabled={!currentIp || whitelistSaving}
                    onClick={handleAddCurrentIp}
                  >
                    {t('auth.security.ipWhitelist.addCurrentIp')}
                  </AppButton>
                </div>
              </div>
              <div className={styles.ruleInputRow}>
                <AppInput
                  size="md"
                  className={styles.cidrInput}
                  value={ruleCidrInput}
                  placeholder={t('auth.security.ipWhitelist.cidrPlaceholder')}
                  aria-label={t('auth.security.ipWhitelist.cidrPlaceholder')}
                  disabled={whitelistSaving}
                  onChange={(event) => {
                    setRuleCidrInput(event.target.value);
                    if (ruleError) {
                      setRuleError(null);
                    }
                  }}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault();
                      handleAddRule();
                    }
                  }}
                />
                <AppInput
                  size="md"
                  className={styles.remarkInput}
                  value={ruleRemarkInput}
                  placeholder={t('auth.security.ipWhitelist.remarkPlaceholder')}
                  aria-label={t('auth.security.ipWhitelist.remarkPlaceholder')}
                  disabled={whitelistSaving}
                  onChange={(event) => setRuleRemarkInput(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault();
                      handleAddRule();
                    }
                  }}
                />
                <AppButton
                  size="md"
                  variant="default"
                  icon={<Plus size={13} aria-hidden="true" />}
                  disabled={whitelistSaving}
                  onClick={handleAddRule}
                >
                  {t('auth.security.ipWhitelist.addRule')}
                </AppButton>
              </div>
              {ruleError ? <InlineNotice type="error" title={ruleError} /> : null}
            </div>

            {rules.length > 0 ? (
              <div className={styles.ruleList}>
                {rules.map((rule) => (
                  <div key={rule.cidr} className={styles.ruleRow}>
                    <code className={styles.ruleCidr}>{rule.cidr}</code>
                    {rule.remark ? (
                      <span className={styles.ruleRemark} title={rule.remark}>
                        {rule.remark}
                      </span>
                    ) : (
                      <span className={styles.ruleRemark} />
                    )}
                    <AppIconButton
                      size="sm"
                      variant="ghost"
                      danger
                      icon={<Trash2 size={13} aria-hidden="true" />}
                      title={t('auth.security.ipWhitelist.ruleDelete')}
                      disabled={whitelistSaving}
                      onClick={() => handleRemoveRule(rule.cidr)}
                    />
                  </div>
                ))}
              </div>
            ) : (
              <div className={styles.emptyRules}>{t('auth.security.ipWhitelist.rulesEmpty')}</div>
            )}

            {whitelistEnabled && rules.length === 0 ? (
              <InlineNotice type="warning" title={t('auth.security.ipWhitelist.rulesEmptyWarning')} />
            ) : null}

            {whitelistNotice ? (
              <InlineNotice
                type={whitelistNotice.type}
                title={whitelistNotice.message}
                closable
                onClose={() => setWhitelistNotice(null)}
              />
            ) : null}

            <div className={styles.footerRow}>
              <span className={styles.envHint}>
                {t('auth.security.ipWhitelist.envDisableHint')}
              </span>
              <AppButton
                variant="primary"
                size="md"
                loading={whitelistSaving}
                disabled={loading || whitelistSaving}
                onClick={() => void handleSaveWhitelist()}
              >
                {t('auth.security.ipWhitelist.save')}
              </AppButton>
            </div>
          </div>

          <div className={`${styles.block} ${styles.blockDivider}`}>
            <div className={styles.blockHeader}>
              <div className={styles.blockHeading}>
                <span className={styles.blockTitle}>{t('auth.security.panelEntry.title')}</span>
                {renderStatusPill(config.panelEntry.enabled, config.panelEntry.disabledByEnv)}
              </div>
              {refreshButton}
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  {t('auth.security.panelEntry.enableLabel')}
                </span>
                <span className={styles.hint}>{t('auth.security.panelEntry.enableHint')}</span>
              </div>
              <AppSwitch
                checked={entryEnabled}
                ariaLabel={t('auth.security.panelEntry.enableLabel')}
                disabled={entrySaving}
                onChange={setEntryEnabled}
              />
            </div>

            <div className={styles.entryPathRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  {t('auth.security.panelEntry.pathLabel')}
                </span>
                <span className={styles.hint}>{t('auth.security.panelEntry.pathHint')}</span>
              </div>
              <div className={styles.entryPathControls}>
                <AppInput
                  size="md"
                  prefix="/"
                  className={styles.entryPathInput}
                  value={entryPathInput}
                  placeholder={t('auth.security.panelEntry.pathPlaceholder')}
                  aria-label={t('auth.security.panelEntry.pathLabel')}
                  invalid={Boolean(entryError)}
                  disabled={entrySaving}
                  onChange={(event) => {
                    setEntryPathInput(event.target.value);
                    if (entryError) {
                      setEntryError(null);
                    }
                  }}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') {
                      event.preventDefault();
                      void handleSaveEntry();
                    }
                  }}
                />
                <AppButton
                  size="md"
                  variant="default"
                  disabled={entrySaving}
                  onClick={handleGenerateEntry}
                >
                  {t('auth.security.panelEntry.generate')}
                </AppButton>
                <AppButton
                  size="md"
                  variant="primary"
                  loading={entrySaving}
                  disabled={loading || entrySaving}
                  onClick={() => void handleSaveEntry()}
                >
                  {t('auth.security.panelEntry.save')}
                </AppButton>
              </div>
            </div>

            {entryError ? <InlineNotice type="error" title={entryError} /> : null}

            {entryPreviewUrl ? (
              <div className={styles.previewBlock}>
                <span className={styles.hint}>
                  {t('auth.security.panelEntry.previewLabel')}
                </span>
                <div className={styles.previewRow}>
                  <code className={styles.previewUrl} title={entryPreviewUrl}>
                    {entryPreviewUrl}
                  </code>
                  <AppButton
                    size="sm"
                    variant="default"
                    icon={previewCopied
                      ? <Check size={13} aria-hidden="true" />
                      : <Copy size={13} aria-hidden="true" />}
                    onClick={() => void handleCopyPreview()}
                  >
                    {previewCopied
                      ? t('auth.security.panelEntry.copied')
                      : t('auth.security.panelEntry.copy')}
                  </AppButton>
                </div>
                <span className={styles.hint}>{t('auth.security.panelEntry.previewHint')}</span>
              </div>
            ) : null}

            {entryNotice ? (
              <InlineNotice
                type={entryNotice.type}
                title={entryNotice.message}
                closable
                onClose={() => setEntryNotice(null)}
              />
            ) : null}

            <div className={styles.footerRow}>
              <span className={styles.envHint}>
                {t('auth.security.panelEntry.envDisableHint')}
              </span>
            </div>
          </div>
        </>
      )}
    </div>
  );
};

export default PanelSecuritySection;
