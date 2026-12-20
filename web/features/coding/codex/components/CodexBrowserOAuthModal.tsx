import React from 'react';
import { Button, Modal, Typography, message } from 'antd';
import { CopyOutlined, ExportOutlined } from '@ant-design/icons';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { openUrl } from '@tauri-apps/plugin-opener';
import { useTranslation } from 'react-i18next';
import {
  cancelCodexOfficialAccountOauth,
  type CodexBrowserOAuthStartResult,
} from '@/services/codexApi';
import { copyTextToClipboard } from '@/services/clipboardApi';
import OAuthCallbackPasteHelper from '@/features/auth/OAuthCallbackPasteHelper';
import styles from './CodexBrowserOAuthModal.module.less';

const { Text } = Typography;

interface CodexAuthStatusEvent {
  sessionId: string;
  status: string;
  message?: string;
  accountId?: string;
}

interface CodexBrowserOAuthModalProps {
  authSession: CodexBrowserOAuthStartResult | null;
  onClose: () => void;
  onCompleted: () => Promise<void>;
}

const TERMINAL_STATUSES = new Set(['authorized', 'cancelled', 'expired', 'error']);

const CodexBrowserOAuthModal: React.FC<CodexBrowserOAuthModalProps> = ({
  authSession,
  onClose,
  onCompleted,
}) => {
  const { t } = useTranslation();
  const [status, setStatus] = React.useState('waiting_for_user');
  const [remainingSeconds, setRemainingSeconds] = React.useState(0);
  // Terminal status is tracked in a ref so the unmount cleanup and close handler
  // see the latest value without waiting for a re-render.
  const terminalStatusRef = React.useRef<string | null>(null);
  const pendingCancelTimerRef = React.useRef<number | null>(null);
  // Keep the listener subscription stable across parent re-renders: a re-listen
  // gap could otherwise swallow the one `authorized` event of the session.
  const onCompletedRef = React.useRef(onCompleted);

  React.useEffect(() => {
    onCompletedRef.current = onCompleted;
  }, [onCompleted]);

  React.useEffect(() => {
    if (!authSession) {
      setRemainingSeconds(0);
      return;
    }
    terminalStatusRef.current = null;
    setStatus('waiting_for_user');
    // StrictMode mounts effects twice; a cancel deferred by the simulated
    // unmount is cleared here so it never reaches the backend.
    if (pendingCancelTimerRef.current !== null) {
      window.clearTimeout(pendingCancelTimerRef.current);
      pendingCancelTimerRef.current = null;
    }
    const updateRemaining = () => {
      setRemainingSeconds(Math.max(0, authSession.expiresAt - Math.floor(Date.now() / 1000)));
    };
    updateRemaining();
    const timer = window.setInterval(updateRemaining, 1000);
    return () => {
      window.clearInterval(timer);
      if (terminalStatusRef.current !== null) {
        return;
      }
      // Defer the cancel: StrictMode's simulated unmount would otherwise close
      // the backend callback listener moments after it opened.
      pendingCancelTimerRef.current = window.setTimeout(() => {
        pendingCancelTimerRef.current = null;
        if (terminalStatusRef.current !== null) {
          return;
        }
        terminalStatusRef.current = 'cancelled';
        void cancelCodexOfficialAccountOauth(authSession.sessionId).catch(() => undefined);
      }, 0);
    };
  }, [authSession]);

  React.useEffect(() => {
    if (!authSession) return;
    let disposed = false;
    let unlisten: UnlistenFn | undefined;
    void listen<CodexAuthStatusEvent>('codex-auth-status', (event) => {
      if (disposed || event.payload.sessionId !== authSession.sessionId) return;
      if (terminalStatusRef.current !== null) return;
      setStatus(event.payload.status);
      if (event.payload.status === 'authorized') {
        terminalStatusRef.current = 'authorized';
        message.success(t('codex.provider.officialAccountOauthSuccess'));
        void onCompletedRef.current();
      } else if (TERMINAL_STATUSES.has(event.payload.status)) {
        terminalStatusRef.current = event.payload.status;
        if (event.payload.status !== 'cancelled') {
          message.error(event.payload.message || t('common.error'));
        }
      }
    }).then((stopListening) => {
      if (disposed) stopListening();
      else unlisten = stopListening;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [authSession, t]);

  const handleClose = async () => {
    if (authSession && terminalStatusRef.current === null) {
      terminalStatusRef.current = 'cancelled';
      await cancelCodexOfficialAccountOauth(authSession.sessionId).catch(() => undefined);
    }
    onClose();
  };

  const handleOpenBrowser = () => {
    if (!authSession) return;
    void openUrl(authSession.authorizeUrl).catch(() => {
      message.error(t('common.error'));
    });
  };

  const handleCopyLink = async () => {
    if (!authSession) return;
    try {
      await copyTextToClipboard(authSession.authorizeUrl);
      message.success(t('common.copied'));
    } catch {
      message.error(t('common.copyFailed'));
    }
  };

  return (
    <Modal
      open={Boolean(authSession)}
      title={t('codex.provider.browserOauthTitle')}
      onCancel={() => void handleClose()}
      footer={<Button onClick={() => void handleClose()}>{t('common.cancel')}</Button>}
      width={560}
    >
      {authSession && (
        <div className={styles.content}>
          <Text className={styles.hint}>{t('codex.provider.browserOauthHint')}</Text>
          <div className={styles.authBox}>
            <div className={styles.authUrl}>{authSession.authorizeUrl}</div>
            <div className={styles.actionRow}>
              <Button type="primary" icon={<ExportOutlined />} onClick={handleOpenBrowser}>
                {t('codex.provider.browserOauthOpenBrowser')}
              </Button>
              <Button icon={<CopyOutlined />} onClick={() => void handleCopyLink()}>
                {t('codex.provider.browserOauthCopyLink')}
              </Button>
            </div>
          </div>
          <Text className={styles.statusText}>
            {t('codex.provider.browserOauthStatus', {
              status,
              seconds: remainingSeconds,
            })}
          </Text>
          <OAuthCallbackPasteHelper compact />
        </div>
      )}
    </Modal>
  );
};

export default CodexBrowserOAuthModal;
