import React from 'react';
import { Button, Input, Modal, Select } from '@/ui';
import { Activity } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import {
  saveProxyProfile,
  testProxyDraft,
  type ProxyProfile,
  type ProxyProtocol,
  type ProxyTestResult,
} from '@/services';
import { parseProxyUrlInput } from '../utils/proxyPoolHelpers';
import styles from './NetworkProxySettings.module.less';

interface ProxyProfileEditorModalProps {
  open: boolean;
  /** `null` creates a new profile; a row edits it. */
  profile: ProxyProfile | null;
  onClose: () => void;
  onSaved: (profile: ProxyProfile) => void;
}

const formatErrorDetail = (error: unknown): string => {
  if (error instanceof Error && error.message.trim()) {
    return error.message;
  }
  if (typeof error === 'string' && error.trim()) {
    return error;
  }
  return '';
};

const parsePortInput = (raw: string): number | null => {
  const trimmed = raw.trim();
  if (!/^\d{1,5}$/.test(trimmed)) {
    return null;
  }
  const port = Number(trimmed);
  return port >= 1 && port <= 65535 ? port : null;
};

const PROTOCOL_VALUES: readonly ProxyProtocol[] = ['http', 'https', 'socks5'];

const ProxyProfileEditorModal: React.FC<ProxyProfileEditorModalProps> = ({
  open,
  profile,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();

  const [name, setName] = React.useState('');
  const [protocol, setProtocol] = React.useState<ProxyProtocol>('http');
  const [host, setHost] = React.useState('');
  const [portInput, setPortInput] = React.useState('');
  const [username, setUsername] = React.useState('');
  const [password, setPassword] = React.useState('');
  const [pasteValue, setPasteValue] = React.useState('');
  const [pasteError, setPasteError] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [testing, setTesting] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [testResult, setTestResult] = React.useState<ProxyTestResult | null>(null);
  const requestSeqRef = React.useRef(0);

  React.useEffect(() => {
    requestSeqRef.current += 1;
    if (!open) {
      return;
    }
    setName(profile?.name ?? '');
    setProtocol(profile?.protocol ?? 'http');
    setHost(profile?.host ?? '');
    setPortInput(profile ? String(profile.port) : '');
    setUsername(profile?.username ?? '');
    setPassword(profile?.password ?? '');
    setPasteValue('');
    setPasteError(false);
    setFormError(null);
    setTesting(false);
    setSaving(false);
    setTestResult(profile?.lastTest ?? null);
  }, [open, profile]);

  const clearNetworkResult = () => {
    // Invalidate any in-flight draft test so an older result can't land after
    // the user edited the endpoint.
    requestSeqRef.current += 1;
    setTesting(false);
    setTestResult(null);
    setFormError(null);
  };

  const applyParsedUrl = (raw: string): boolean => {
    const parsed = parseProxyUrlInput(raw);
    if (!parsed) {
      setPasteError(true);
      return false;
    }
    setProtocol(parsed.protocol);
    setHost(parsed.host);
    setPortInput(String(parsed.port));
    setUsername(parsed.username);
    setPassword(parsed.password);
    setPasteError(false);
    clearNetworkResult();
    return true;
  };

  const handlePasteValueChange = (value: string) => {
    setPasteValue(value);
    if (!value.trim()) {
      setPasteError(false);
      return;
    }
    if (parseProxyUrlInput(value)) {
      applyParsedUrl(value);
    } else {
      setPasteError(false);
    }
  };

  const handleParsePaste = () => {
    if (!pasteValue.trim()) {
      setPasteError(false);
      return;
    }
    applyParsedUrl(pasteValue);
  };

  const buildValidatedInput = (requireName: boolean): {
    name: string;
    protocol: ProxyProtocol;
    host: string;
    port: number;
    username: string | null;
    password: string | null;
  } | null => {
    const trimmedName = name.trim();
    const trimmedHost = host.trim();
    if (requireName && !trimmedName) {
      setFormError(t('settings.network.editor.nameRequired'));
      return null;
    }
    if (!trimmedHost) {
      setFormError(t('settings.network.editor.hostRequired'));
      return null;
    }
    if (!portInput.trim()) {
      setFormError(t('settings.network.editor.portRequired'));
      return null;
    }
    const port = parsePortInput(portInput);
    if (port === null) {
      setFormError(t('settings.network.editor.portInvalid'));
      return null;
    }
    return {
      name: trimmedName || trimmedHost,
      protocol,
      host: trimmedHost,
      port,
      username: username.trim() || null,
      password: password || null,
    };
  };

  const handleTestConnection = async () => {
    setFormError(null);
    const values = buildValidatedInput(false);
    if (!values) {
      return;
    }
    const seq = requestSeqRef.current + 1;
    requestSeqRef.current = seq;
    setTesting(true);
    setTestResult(null);
    try {
      const result = await testProxyDraft({
        id: profile?.id ?? null,
        ...values,
        enabled: profile?.enabled ?? true,
      });
      if (seq !== requestSeqRef.current) {
        return;
      }
      setTestResult(result);
    } catch (error) {
      if (seq !== requestSeqRef.current) {
        return;
      }
      setTestResult({
        ok: false,
        error: formatErrorDetail(error) || t('settings.network.editor.testInvokeFailed'),
        testedAt: new Date().toISOString(),
      });
    } finally {
      if (seq === requestSeqRef.current) {
        setTesting(false);
      }
    }
  };

  const handleSave = async () => {
    setFormError(null);
    const values = buildValidatedInput(true);
    if (!values) {
      return;
    }
    setSaving(true);
    try {
      const saved = await saveProxyProfile({
        id: profile?.id ?? null,
        ...values,
        enabled: profile?.enabled ?? true,
      });
      onSaved(saved);
    } catch (error) {
      const detail = formatErrorDetail(error) || String(error);
      setFormError(t('settings.network.editor.saveFailed', { error: detail }));
    } finally {
      setSaving(false);
    }
  };

  const protocolOptions = React.useMemo<Array<{ value: ProxyProtocol; label: string }>>(
    () => PROTOCOL_VALUES.map((value) => ({
      value,
      label: value === 'socks5' ? 'SOCKS5' : value.toUpperCase(),
    })),
    [],
  );

  const testLatency = testResult?.latencyMs;
  const hasTestLatency = typeof testLatency === 'number' && Number.isFinite(testLatency);

  return (
    <Modal
      open={open}
      title={profile
        ? t('settings.network.editor.editTitle')
        : t('settings.network.editor.createTitle')}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      destroyOnHidden
    >
      <div className={styles.editorContent}>
        <div className={styles.pasteSection}>
          <span className={styles.formLabel}>{t('settings.network.editor.pasteLabel')}</span>
          <div className={styles.pasteRow}>
            <Input
              value={pasteValue}
              onChange={(event) => handlePasteValueChange(event.target.value)}
              onBlur={() => {
                if (pasteValue.trim() && !parseProxyUrlInput(pasteValue)) {
                  setPasteError(true);
                }
              }}
              onPressEnter={handleParsePaste}
              placeholder={t('settings.network.editor.pastePlaceholder')}
              className={styles.pasteInput}
              autoComplete="off"
              aria-label={t('settings.network.editor.pasteLabel')}
            />
            <Button disabled={!pasteValue.trim()} onClick={handleParsePaste}>
              {t('settings.network.editor.parse')}
            </Button>
          </div>
          <span className={styles.inlineHint}>{t('settings.network.editor.pasteHint')}</span>
          {pasteError ? (
            <InlineNotice type="warning" title={t('settings.network.editor.parseFailed')} />
          ) : null}
        </div>

        <div className={styles.editorForm}>
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('settings.network.editor.name')}</span>
            <div className={styles.formControl}>
              <Input
                value={name}
                onChange={(event) => setName(event.target.value)}
                placeholder={t('settings.network.editor.namePlaceholder')}
                maxLength={80}
                className={styles.fieldInput}
              />
            </div>
          </div>

          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('settings.network.editor.protocol')}</span>
            <div className={styles.formControl}>
              <Select<ProxyProtocol>
                value={protocol}
                options={protocolOptions}
                onChange={(value) => {
                  setProtocol(value);
                  clearNetworkResult();
                }}
                className={styles.protocolSelect}
              />
            </div>
          </div>

          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('settings.network.editor.host')}</span>
            <div className={styles.formControl}>
              <Input
                value={host}
                onChange={(event) => {
                  setHost(event.target.value);
                  clearNetworkResult();
                }}
                placeholder={t('settings.network.editor.hostPlaceholder')}
                className={styles.fieldInput}
                autoComplete="off"
              />
            </div>
          </div>

          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('settings.network.editor.port')}</span>
            <div className={styles.formControl}>
              <Input
                value={portInput}
                onChange={(event) => {
                  setPortInput(event.target.value.replace(/[^\d]/g, '').slice(0, 5));
                  clearNetworkResult();
                }}
                placeholder={t('settings.network.editor.portPlaceholder')}
                className={styles.portInput}
                inputMode="numeric"
                autoComplete="off"
              />
            </div>
          </div>

          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('settings.network.editor.username')}</span>
            <div className={styles.formControl}>
              <Input
                value={username}
                onChange={(event) => {
                  setUsername(event.target.value);
                  clearNetworkResult();
                }}
                placeholder={t('settings.network.editor.usernamePlaceholder')}
                className={styles.fieldInput}
                autoComplete="off"
              />
            </div>
          </div>

          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('settings.network.editor.password')}</span>
            <div className={styles.formControl}>
              <Input.Password
                value={password}
                onChange={(event) => {
                  setPassword(event.target.value);
                  clearNetworkResult();
                }}
                placeholder={t('settings.network.editor.passwordPlaceholder')}
                className={styles.fieldInput}
                autoComplete="new-password"
                visibilityToggle
              />
            </div>
          </div>

          <span className={styles.inlineHint}>{t('settings.network.editor.authHint')}</span>

          {formError ? (
            <InlineNotice type="error" title={formError} />
          ) : null}

          {testing ? (
            <InlineNotice type="info" title={t('settings.network.editor.testing')} />
          ) : testResult ? (
            testResult.ok ? (
              <InlineNotice
                type="success"
                title={hasTestLatency
                  ? t('settings.network.editor.testOkLatency', { ms: Math.round(testLatency as number) })
                  : t('settings.network.editor.testOk')}
              />
            ) : (
              <InlineNotice
                type="error"
                title={t('settings.network.editor.testFailed')}
                description={testResult.error || t('settings.network.editor.testFailedUnknown')}
              />
            )
          ) : null}
        </div>

        <div className={styles.editorFooter}>
          <Button
            icon={<Activity size={14} aria-hidden="true" />}
            loading={testing}
            disabled={saving}
            onClick={() => void handleTestConnection()}
          >
            {testing
              ? t('settings.network.editor.testingAction')
              : t('settings.network.editor.testConnection')}
          </Button>
          <div className={styles.editorFooterActions}>
            <Button onClick={onClose} disabled={saving}>
              {t('common.cancel')}
            </Button>
            <Button
              type="primary"
              loading={saving}
              disabled={testing}
              onClick={() => void handleSave()}
            >
              {saving ? t('settings.network.editor.saving') : t('common.save')}
            </Button>
          </div>
        </div>
      </div>
    </Modal>
  );
};

export default ProxyProfileEditorModal;
