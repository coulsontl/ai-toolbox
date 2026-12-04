import React from 'react';
import { Button } from 'antd';
import { Copy, Upload } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  disabled: boolean;
  copyDisabled?: boolean;
  importOpen: boolean;
  onCopy: () => void;
  onToggleImport: () => void;
}

const GatewayPrivacyTransferButtons: React.FC<Props> = ({
  disabled,
  copyDisabled = false,
  importOpen,
  onCopy,
  onToggleImport,
}) => {
  const { t } = useTranslation();

  return (
    <div className={styles.toolbar}>
      <Button
        className={styles.actionButton}
        disabled={disabled || copyDisabled}
        icon={<Copy size={14} aria-hidden="true" />}
        onClick={onCopy}
      >
        {t('gateway.privacy.transfer.copy')}
      </Button>
      <Button
        className={styles.actionButton}
        disabled={disabled}
        aria-expanded={importOpen}
        icon={<Upload size={14} aria-hidden="true" />}
        onClick={onToggleImport}
      >
        {t('gateway.privacy.transfer.import')}
      </Button>
    </div>
  );
};

export default GatewayPrivacyTransferButtons;
