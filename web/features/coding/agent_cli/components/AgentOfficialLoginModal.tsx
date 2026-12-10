import React from 'react';
import { App, Button, Input, Modal, Spin, Typography } from 'antd';
import {
  CopyOutlined,
  ExportOutlined,
  ReloadOutlined,
  ScanOutlined,
} from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { openExternalUrl } from '@/services/appApi';
import { copyTextToClipboard } from '@/services/clipboardApi';
import type { AgentOfficialLoginStart } from '@/services/pluginAgentsApi';
import styles from './AgentOfficialLoginModal.module.less';

const { Text } = Typography;

export interface AgentOfficialLoginModalProps {
  open: boolean;
  session: AgentOfficialLoginStart | null;
  remainingSeconds: number;
  submitting: boolean;
  /** Backend/validation failure rendered inside the dialog. */
  error: string | null;
  onCancel: () => void;
  onSubmit: (value: string) => void;
  /** Reopen the terminal / the Antigravity desktop app for the fallback flows. */
  onReopen: () => void;
  /** Return the callback URL currently in the clipboard, or `null`. */
  onDetectClipboard: () => Promise<string | null>;
}

/**
 * Official sign-in guidance for managed plugin agents.
 *
 * The backend owns the actual flow; this dialog only explains the official
 * path, offers the authorization link and lets the user hand back the callback
 * URL. Detection is a convenience: a detected callback is never submitted
 * silently, because pressing the button is the user's confirmation that the
 * value belongs to this login.
 */
const AgentOfficialLoginModal: React.FC<AgentOfficialLoginModalProps> = ({
  open,
  session,
  remainingSeconds,
  submitting,
  error,
  onCancel,
  onSubmit,
  onReopen,
  onDetectClipboard,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const [callbackValue, setCallbackValue] = React.useState('');
  const [detectedValue, setDetectedValue] = React.useState<string | null>(null);
  const [detecting, setDetecting] = React.useState(false);
  const [validationError, setValidationError] = React.useState<string | null>(null);
  const detectInFlightRef = React.useRef(false);

  // A new flow must not inherit the previous flow's input or detection.
  React.useEffect(() => {
    setCallbackValue('');
    setDetectedValue(null);
    setDetecting(false);
    setValidationError(null);
    detectInFlightRef.current = false;
  }, [session?.flowId]);

  const detectClipboard = React.useCallback(async () => {
    if (!session || session.surface !== 'acp' || detectInFlightRef.current) {
      return;
    }
    detectInFlightRef.current = true;
    setDetecting(true);
    try {
      const value = await onDetectClipboard();
      const trimmed = value?.trim();
      if (trimmed) {
        setDetectedValue(trimmed);
      }
    } catch {
      // Clipboard probing is optional; a failure must not interrupt the flow.
    } finally {
      detectInFlightRef.current = false;
      setDetecting(false);
    }
  }, [onDetectClipboard, session]);

  // Returning from the browser focuses the window; that is the moment the
  // callback URL is most likely to be in the clipboard.
  React.useEffect(() => {
    if (!open || session?.surface !== 'acp') {
      return;
    }
    const handleWindowFocus = () => {
      void detectClipboard();
    };
    window.addEventListener('focus', handleWindowFocus);
    return () => window.removeEventListener('focus', handleWindowFocus);
  }, [detectClipboard, open, session?.surface]);

  const submitValue = (value: string) => {
    const trimmed = value.trim();
    if (!trimmed) {
      setValidationError(t('agentCli.officialAccounts.loginCallbackRequired'));
      return;
    }
    setValidationError(null);
    // Keep the detected-callback banner until the flow actually closes, so a
    // rejected submission can be retried without re-reading the clipboard.
    onSubmit(trimmed);
  };

  const handleOpenBrowser = () => {
    if (!session?.authUrl) {
      return;
    }
    void openExternalUrl(session.authUrl).catch(() => {
      message.error(t('common.error'));
    });
  };

  const handleCopyLink = async () => {
    if (!session?.authUrl) {
      return;
    }
    try {
      await copyTextToClipboard(session.authUrl);
      message.success(t('agentCli.officialAccounts.loginLinkCopied'));
    } catch {
      message.error(t('common.copyFailed'));
    }
  };

  if (!session) {
    return null;
  }

  const statusLine = (
    <div className={styles.status}>
      {remainingSeconds > 0 ? <Spin size="small" /> : null}
      <Text className={styles.statusText}>
        {remainingSeconds > 0
          ? `${t('agentCli.officialAccounts.loginWaiting')} · ${t(
              'agentCli.officialAccounts.loginRemaining',
              { seconds: remainingSeconds },
            )}`
          : t('agentCli.officialAccounts.loginExpired')}
      </Text>
    </div>
  );

  let body: React.ReactNode;
  if (session.surface === 'acp') {
    body = (
      <>
        <Text className={styles.hint}>{t('agentCli.officialAccounts.loginAcpHint')}</Text>
        {session.authUrl ? (
          <div className={styles.authBox}>
            <div className={styles.authUrl}>{session.authUrl}</div>
            <div className={styles.actionRow}>
              <Button type="primary" icon={<ExportOutlined />} onClick={handleOpenBrowser}>
                {t('agentCli.officialAccounts.loginOpenBrowser')}
              </Button>
              <Button icon={<CopyOutlined />} onClick={() => void handleCopyLink()}>
                {t('agentCli.officialAccounts.loginCopyLink')}
              </Button>
              <Button
                type="text"
                icon={<ScanOutlined />}
                loading={detecting}
                onClick={() => void detectClipboard()}
              >
                {t('agentCli.officialAccounts.loginDetectClipboard')}
              </Button>
            </div>
          </div>
        ) : null}
        {detectedValue ? (
          <InlineNotice
            type="success"
            title={t('agentCli.officialAccounts.loginClipboardDetected')}
            description={(
              <Text code style={{ fontSize: 11, wordBreak: 'break-all' }}>
                {detectedValue}
              </Text>
            )}
            action={(
              <Button
                size="small"
                type="primary"
                onClick={() => submitValue(detectedValue)}
              >
                {t('agentCli.officialAccounts.loginClipboardFillSubmit')}
              </Button>
            )}
          />
        ) : null}
        <Text className={styles.hint}>{t('agentCli.officialAccounts.loginManualHint')}</Text>
        <div className={styles.formFieldRow}>
          <Text className={styles.fieldLabel}>
            {t('agentCli.officialAccounts.loginCallbackLabel')}
          </Text>
          <div className={styles.fieldWithAction}>
            <Input
              className={styles.inputFlex}
              value={callbackValue}
              disabled={submitting}
              placeholder={t('agentCli.officialAccounts.loginCallbackPlaceholder')}
              onChange={(event) => {
                setCallbackValue(event.target.value);
                setValidationError(null);
              }}
              onPressEnter={() => submitValue(callbackValue)}
            />
            <Button
              type="primary"
              loading={submitting}
              onClick={() => submitValue(callbackValue)}
            >
              {t('agentCli.officialAccounts.loginSubmit')}
            </Button>
          </div>
        </div>
        {validationError || error ? (
          <InlineNotice type="error" title={validationError ?? error} />
        ) : null}
        <div className={styles.footerRow}>
          {statusLine}
          <Button onClick={onCancel}>{t('common.cancel')}</Button>
        </div>
      </>
    );
  } else if (session.surface === 'terminal') {
    body = (
      <>
        <Text className={styles.hint}>{t('agentCli.officialAccounts.loginTerminalHint')}</Text>
        <div className={styles.actionRow}>
          <Button icon={<ReloadOutlined />} onClick={onReopen}>
            {t('agentCli.officialAccounts.loginReopenTerminal')}
          </Button>
        </div>
        {error ? <InlineNotice type="error" title={error} /> : null}
        <div className={styles.footerRow}>
          {statusLine}
          <Button onClick={onCancel}>{t('common.cancel')}</Button>
        </div>
      </>
    );
  } else {
    body = (
      <>
        <Text className={styles.hint}>{t('agentCli.officialAccounts.loginDesktopHint')}</Text>
        <div className={styles.actionRow}>
          <Button icon={<ExportOutlined />} onClick={onReopen}>
            {t('agentCli.officialAccounts.loginOpenDesktop')}
          </Button>
        </div>
        {error ? <InlineNotice type="error" title={error} /> : null}
        <div className={styles.footerRow}>
          {statusLine}
          <Button onClick={onCancel}>{t('common.cancel')}</Button>
        </div>
      </>
    );
  }

  return (
    <Modal
      open={open}
      title={t('agentCli.officialAccounts.loginTitle')}
      width={640}
      footer={null}
      onCancel={onCancel}
    >
      <div className={styles.content}>{body}</div>
    </Modal>
  );
};

export default AgentOfficialLoginModal;
