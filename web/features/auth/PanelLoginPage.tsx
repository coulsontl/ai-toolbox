import React from 'react';
import { Button, Input, Typography } from '@/ui';
import { useTranslation } from 'react-i18next';
import { LockKeyhole, Server, ShieldCheck } from 'lucide-react';
import InlineNotice from '@/components/common/InlineNotice';
import { PanelAuthError, useRuntimeStore } from '@/stores/runtimeStore';
import styles from './PanelLoginPage.module.less';

interface PanelLoginPageProps {
  mode: 'setup' | 'login';
}

const PanelLoginPage: React.FC<PanelLoginPageProps> = ({ mode }) => {
  const { t } = useTranslation();
  const setupAdmin = useRuntimeStore((state) => state.setupAdmin);
  const login = useRuntimeStore((state) => state.login);
  const sessionExpired = useRuntimeStore((state) => state.sessionExpired);
  const clearSessionExpired = useRuntimeStore((state) => state.clearSessionExpired);

  const [username, setUsername] = React.useState('');
  const [password, setPassword] = React.useState('');
  const [confirmPassword, setConfirmPassword] = React.useState('');
  const [submitting, setSubmitting] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [rateLimitSeconds, setRateLimitSeconds] = React.useState<number | null>(null);

  const isSetup = mode === 'setup';

  React.useEffect(() => {
    if (isSetup) {
      clearSessionExpired();
    }
  }, [isSetup, clearSessionExpired]);

  const handleSubmit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (submitting) return;
    setFormError(null);
    setRateLimitSeconds(null);

    const trimmedUsername = username.trim();
    if (!trimmedUsername) {
      setFormError(t('auth.usernameRequired'));
      return;
    }
    if (!password) {
      setFormError(t('auth.passwordRequired'));
      return;
    }
    if (isSetup) {
      if (password.length < 8) {
        setFormError(t('auth.passwordMinLength'));
        return;
      }
      if (password !== confirmPassword) {
        setFormError(t('auth.passwordMismatch'));
        return;
      }
    }

    setSubmitting(true);
    try {
      if (isSetup) {
        await setupAdmin(trimmedUsername, password);
      } else {
        await login(trimmedUsername, password);
      }
    } catch (error) {
      if (error instanceof PanelAuthError) {
        if (error.status === 429) {
          setRateLimitSeconds(error.retryAfterSeconds ?? 60);
          setFormError(t('auth.rateLimited', { seconds: error.retryAfterSeconds ?? 60 }));
        } else {
          setFormError(error.message || (isSetup ? t('auth.setupFailed') : t('auth.loginFailed')));
        }
      } else {
        setFormError(error instanceof Error ? error.message : String(error));
      }
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className={styles.page}>
      <div className={styles.panel}>
        <div className={styles.brandRow}>
          <span className={styles.brandIcon} aria-hidden="true">
            <Server size={18} strokeWidth={2} />
          </span>
          <div className={styles.brandText}>
            <div className={styles.brandName}>AI Toolbox</div>
            <div className={styles.brandMeta}>{t('auth.serverMeta')}</div>
          </div>
        </div>

        <div className={styles.heading}>
          <Typography.Title level={4} className={styles.title}>
            {isSetup ? t('auth.setupTitle') : t('auth.loginTitle')}
          </Typography.Title>
          <p className={styles.subtitle}>
            {isSetup ? t('auth.setupSubtitle') : t('auth.loginSubtitle')}
          </p>
        </div>

        {!isSetup && sessionExpired ? (
          <InlineNotice type="warning" title={t('auth.sessionExpired')} />
        ) : null}

        {formError ? (
          <InlineNotice
            type="error"
            title={formError}
            description={
              rateLimitSeconds !== null
                ? t('auth.rateLimitedHint', { seconds: rateLimitSeconds })
                : undefined
            }
            closable
            onClose={() => {
              setFormError(null);
              setRateLimitSeconds(null);
            }}
          />
        ) : null}

        <form className={styles.form} onSubmit={(event) => void handleSubmit(event)} autoComplete="off">
          <label className={styles.field}>
            <span className={styles.label}>{t('auth.usernameLabel')}</span>
            <Input
              value={username}
              onChange={(event) => setUsername(event.target.value)}
              placeholder={t('auth.usernamePlaceholder')}
              autoFocus
              autoComplete="username"
              disabled={submitting}
            />
          </label>

          <label className={styles.field}>
            <span className={styles.label}>{t('auth.passwordLabel')}</span>
            <Input.Password
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              placeholder={isSetup ? t('auth.passwordSetupPlaceholder') : t('auth.passwordPlaceholder')}
              autoComplete={isSetup ? 'new-password' : 'current-password'}
              disabled={submitting}
            />
          </label>

          {isSetup ? (
            <>
              <label className={styles.field}>
                <span className={styles.label}>{t('auth.confirmPasswordLabel')}</span>
                <Input.Password
                  value={confirmPassword}
                  onChange={(event) => setConfirmPassword(event.target.value)}
                  placeholder={t('auth.confirmPasswordPlaceholder')}
                  autoComplete="new-password"
                  disabled={submitting}
                />
              </label>
              <div className={styles.hint}>
                <LockKeyhole size={12} aria-hidden="true" />
                <span>{t('auth.passwordRuleHint')}</span>
              </div>
            </>
          ) : null}

          <Button
            type="primary"
            htmlType="submit"
            loading={submitting}
            block
            icon={isSetup ? <ShieldCheck size={14} /> : undefined}
          >
            {isSetup ? t('auth.setupButton') : t('auth.loginButton')}
          </Button>
        </form>

        <p className={styles.footerHint}>
          {isSetup ? t('auth.setupFooterHint') : t('auth.loginFooterHint')}
        </p>
      </div>
    </div>
  );
};

export default PanelLoginPage;
