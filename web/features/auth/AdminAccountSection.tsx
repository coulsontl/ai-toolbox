import React from 'react';
import { Button, Input, Typography } from '@/ui';
import { useTranslation } from 'react-i18next';
import { LogOut, KeyRound, UserRound } from 'lucide-react';
import InlineNotice from '@/components/common/InlineNotice';
import { PanelAuthError, useRuntimeStore } from '@/stores/runtimeStore';
import OAuthCallbackPasteHelper from './OAuthCallbackPasteHelper';
import styles from './AdminAccountSection.module.less';

/**
 * Settings -> Security "Admin Account & Security" block, server mode only.
 */
const AdminAccountSection: React.FC = () => {
  const { t } = useTranslation();
  const runtimeMode = useRuntimeStore((state) => state.runtimeMode);
  const username = useRuntimeStore((state) => state.username);
  const changePassword = useRuntimeStore((state) => state.changePassword);
  const logout = useRuntimeStore((state) => state.logout);

  const [currentPassword, setCurrentPassword] = React.useState('');
  const [newPassword, setNewPassword] = React.useState('');
  const [confirmPassword, setConfirmPassword] = React.useState('');
  const [submitting, setSubmitting] = React.useState(false);
  const [feedback, setFeedback] = React.useState<
    { type: 'success' | 'error'; message: string } | null
  >(null);

  if (runtimeMode !== 'server') {
    return null;
  }

  const handleChangePassword = async () => {
    setFeedback(null);
    if (!currentPassword) {
      setFeedback({ type: 'error', message: t('auth.admin.currentPasswordRequired') });
      return;
    }
    if (newPassword.length < 8) {
      setFeedback({ type: 'error', message: t('auth.passwordMinLength') });
      return;
    }
    if (newPassword !== confirmPassword) {
      setFeedback({ type: 'error', message: t('auth.passwordMismatch') });
      return;
    }
    setSubmitting(true);
    try {
      await changePassword(currentPassword, newPassword);
      setCurrentPassword('');
      setNewPassword('');
      setConfirmPassword('');
      setFeedback({ type: 'success', message: t('auth.admin.passwordChanged') });
    } catch (error) {
      const message = error instanceof PanelAuthError
        ? error.message || t('auth.admin.passwordChangeFailed')
        : error instanceof Error
          ? error.message
          : String(error);
      setFeedback({ type: 'error', message });
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className={styles.section}>
      <div className={styles.sectionHeader}>
        <div className={styles.sectionHeading}>
          <span className={styles.sectionTitle}>{t('auth.admin.title')}</span>
          <span className={styles.sectionSubtitle}>{t('auth.admin.subtitle')}</span>
        </div>
        <Button
          danger
          icon={<LogOut size={13} />}
          onClick={() => void logout()}
        >
          {t('auth.admin.logout')}
        </Button>
      </div>

      <div className={styles.accountRow}>
        <UserRound size={14} aria-hidden="true" />
        <span className={styles.accountLabel}>{t('auth.admin.currentUser')}</span>
        <Typography.Text strong>{username || '-'}</Typography.Text>
      </div>

      <div className={styles.passwordBlock}>
        <div className={styles.passwordHeader}>
          <KeyRound size={14} aria-hidden="true" />
          <span className={styles.passwordTitle}>{t('auth.admin.changePassword')}</span>
        </div>
        <div className={styles.passwordGrid}>
          <Input.Password
            value={currentPassword}
            onChange={(event) => setCurrentPassword(event.target.value)}
            placeholder={t('auth.admin.currentPasswordPlaceholder')}
            aria-label={t('auth.admin.currentPasswordPlaceholder')}
            autoComplete="current-password"
            disabled={submitting}
          />
          <Input.Password
            value={newPassword}
            onChange={(event) => setNewPassword(event.target.value)}
            placeholder={t('auth.admin.newPasswordPlaceholder')}
            aria-label={t('auth.admin.newPasswordPlaceholder')}
            autoComplete="new-password"
            disabled={submitting}
          />
          <Input.Password
            value={confirmPassword}
            onChange={(event) => setConfirmPassword(event.target.value)}
            placeholder={t('auth.admin.confirmPasswordPlaceholder')}
            aria-label={t('auth.admin.confirmPasswordPlaceholder')}
            autoComplete="new-password"
            disabled={submitting}
          />
        </div>
        {feedback ? (
          <InlineNotice
            type={feedback.type}
            title={feedback.message}
            closable
            onClose={() => setFeedback(null)}
          />
        ) : null}
        <div className={styles.passwordActions}>
          <Button
            type="primary"
            loading={submitting}
            onClick={() => void handleChangePassword()}
          >
            {t('auth.admin.changePasswordButton')}
          </Button>
        </div>
      </div>

      <OAuthCallbackPasteHelper compact />
    </div>
  );
};

export default AdminAccountSection;
