import React from 'react';
import { Button, Input } from 'antd';
import { useTranslation } from 'react-i18next';
import { ClipboardPaste } from 'lucide-react';
import InlineNotice from '@/components/common/InlineNotice';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { buildPanelAuthHeaders } from '@/platform/web-shim/session';
import styles from './OAuthCallbackPasteHelper.module.less';

interface OAuthCallbackPasteHelperProps {
  /** Optional shorter label used inside compact modal layouts. */
  compact?: boolean;
}

/**
 * Docker/remote OAuth fallback: the browser is on the user's machine, so the
 * localhost callback never reaches the server. Users paste the full callback
 * URL returned by the provider and the server completes the exchange.
 * Renders only in server mode.
 */
const OAuthCallbackPasteHelper: React.FC<OAuthCallbackPasteHelperProps> = ({ compact = false }) => {
  const { t } = useTranslation();
  const runtimeMode = useRuntimeStore((state) => state.runtimeMode);
  const [callbackUrl, setCallbackUrl] = React.useState('');
  const [submitting, setSubmitting] = React.useState(false);
  const [result, setResult] = React.useState<
    { type: 'success' | 'error'; message: string } | null
  >(null);

  if (runtimeMode !== 'server') {
    return null;
  }

  const handleSubmit = async () => {
    const trimmed = callbackUrl.trim();
    if (!trimmed) {
      setResult({ type: 'error', message: t('auth.oauthHelper.emptyUrl') });
      return;
    }
    setSubmitting(true);
    setResult(null);
    try {
      const response = await fetch('/api/oauth/complete-url', {
        method: 'POST',
        credentials: 'include',
        headers: buildPanelAuthHeaders({ 'Content-Type': 'application/json' }),
        body: JSON.stringify({ callbackUrl: trimmed }),
      });
      let payload: { ok?: boolean; message?: string; error?: string } | null = null;
      try {
        payload = await response.json();
      } catch {
        payload = null;
      }
      if (!response.ok || !payload?.ok) {
        throw new Error(payload?.error || t('auth.oauthHelper.failed'));
      }
      setResult({
        type: 'success',
        message: payload.message || t('auth.oauthHelper.success'),
      });
      setCallbackUrl('');
    } catch (error) {
      setResult({
        type: 'error',
        message: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className={[styles.container, compact ? styles.compact : ''].filter(Boolean).join(' ')}>
      <div className={styles.header}>
        <ClipboardPaste size={14} aria-hidden="true" />
        <span className={styles.title}>{t('auth.oauthHelper.title')}</span>
      </div>
      <p className={styles.description}>{t('auth.oauthHelper.description')}</p>
      <div className={styles.inputRow}>
        <Input.TextArea
          value={callbackUrl}
          onChange={(event) => setCallbackUrl(event.target.value)}
          placeholder={t('auth.oauthHelper.placeholder')}
          autoSize={{ minRows: 2, maxRows: 4 }}
          disabled={submitting}
          aria-label={t('auth.oauthHelper.title')}
        />
        <Button
          type="primary"
          size={compact ? 'small' : 'middle'}
          loading={submitting}
          onClick={() => void handleSubmit()}
        >
          {t('auth.oauthHelper.submit')}
        </Button>
      </div>
      {result ? (
        <InlineNotice
          type={result.type}
          title={result.message}
          closable
          onClose={() => setResult(null)}
        />
      ) : null}
    </div>
  );
};

export default OAuthCallbackPasteHelper;
