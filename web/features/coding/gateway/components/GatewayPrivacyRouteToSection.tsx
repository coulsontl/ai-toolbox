import React from 'react';
import { Input } from 'antd';
import { useTranslation } from 'react-i18next';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  routeTo: string | null;
  disabled: boolean;
  onChange: (routeTo: string | null) => void;
}

/**
 * Optional fallback model for requests that would mask values. The backend
 * decides whether a request actually re-routes; this section only edits the
 * saved model name.
 */
const GatewayPrivacyRouteToSection: React.FC<Props> = ({ routeTo, disabled, onChange }) => {
  const { t } = useTranslation();
  const title = t('gateway.privacy.routeTo.title');

  return (
    <div className={`${styles.routeToSection} ${styles.sectionDivider}`} data-privacy-route-to>
      <span className={styles.label}>{title}</span>
      <Input
        allowClear
        aria-label={title}
        placeholder={t('gateway.privacy.routeTo.placeholder')}
        value={routeTo ?? ''}
        disabled={disabled}
        onChange={(event) => {
          const value = event.target.value;
          onChange(value.length > 0 ? value : null);
        }}
      />
      <p className={styles.helper}>{t('gateway.privacy.routeTo.hint')}</p>
    </div>
  );
};

export default GatewayPrivacyRouteToSection;
