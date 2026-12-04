import React from 'react';
import { Input } from 'antd';
import { useTranslation } from 'react-i18next';
import {
  mergeAllowlist,
  parseAllowlistImport,
} from '../utils/gatewayPrivacyDraft';
import GatewayPrivacyImportPanel from './GatewayPrivacyImportPanel';
import GatewayPrivacyTransferButtons from './GatewayPrivacyTransferButtons';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  text: string;
  values: string[];
  disabled: boolean;
  onCopyText: (text: string) => Promise<void>;
  onTextChange: (text: string) => void;
  onReplaceValues: (values: string[]) => void;
}

const GatewayPrivacyAllowlistSection: React.FC<Props> = ({
  text,
  values,
  disabled,
  onCopyText,
  onTextChange,
  onReplaceValues,
}) => {
  const { t } = useTranslation();
  const [importOpen, setImportOpen] = React.useState(false);

  return (
    <div className={styles.list}>
      <p className={styles.helper}>{t('gateway.privacy.allowlistHint')}</p>
      <GatewayPrivacyTransferButtons
        disabled={disabled}
        copyDisabled={values.length === 0}
        importOpen={importOpen}
        onCopy={() => { void onCopyText(values.join('\n')); }}
        onToggleImport={() => setImportOpen((open) => !open)}
      />
      {importOpen && (
        <GatewayPrivacyImportPanel
          hint={t('gateway.privacy.import.allowlistHint')}
          placeholder={t('gateway.privacy.import.allowlistPlaceholder')}
          applyLabel={t('gateway.privacy.transfer.apply')}
          error={null}
          disabled={disabled}
          onApply={(raw) => {
            onReplaceValues(mergeAllowlist(values, parseAllowlistImport(raw)));
            setImportOpen(false);
          }}
          onCancel={() => setImportOpen(false)}
        />
      )}
      <Input.TextArea
        aria-label={t('gateway.privacy.tabs.allowlist')}
        rows={10}
        disabled={disabled}
        value={text}
        onChange={(event) => onTextChange(event.target.value)}
      />
    </div>
  );
};

export default GatewayPrivacyAllowlistSection;
