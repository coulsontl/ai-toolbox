import React from 'react';
import { Button, Input } from 'antd';
import { Upload } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  hint: string;
  placeholder: string;
  applyLabel: string;
  error: string | null;
  disabled: boolean;
  onApply: (raw: string) => void;
  onCancel: () => void;
}

/** Paste-or-file import shared by words, custom rules and the allowlist. */
const GatewayPrivacyImportPanel: React.FC<Props> = ({
  hint,
  placeholder,
  applyLabel,
  error,
  disabled,
  onApply,
  onCancel,
}) => {
  const { t } = useTranslation();
  const [text, setText] = React.useState('');
  const [fileError, setFileError] = React.useState<string | null>(null);
  const fileInput = React.useRef<HTMLInputElement>(null);

  const handleFileChange = async (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    try {
      setText(await file.text());
      setFileError(null);
    } catch (readError) {
      setFileError(t('gateway.privacy.transfer.readFailed', { error: String(readError) }));
    }
  };

  const message = error ?? fileError;

  return (
    <div className={styles.importPanel}>
      <p className={styles.helper}>{hint}</p>
      <Input.TextArea
        rows={4}
        value={text}
        disabled={disabled}
        placeholder={placeholder}
        onChange={(event) => {
          setText(event.target.value);
          setFileError(null);
        }}
      />
      <input
        ref={fileInput}
        type="file"
        accept=".json,.txt,.csv,application/json,text/plain"
        className={styles.hiddenFileInput}
        onChange={(event) => { void handleFileChange(event); }}
      />
      <div className={styles.importActions}>
        <Button
          className={styles.actionButton}
          disabled={disabled}
          icon={<Upload size={14} aria-hidden="true" />}
          onClick={() => fileInput.current?.click()}
        >
          {t('gateway.privacy.transfer.chooseFile')}
        </Button>
        <Button
          className={styles.actionButton}
          disabled={disabled || text.trim().length === 0}
          onClick={() => onApply(text)}
        >
          {applyLabel}
        </Button>
        <Button className={styles.actionButton} disabled={disabled} onClick={onCancel}>
          {t('gateway.privacy.cancel')}
        </Button>
      </div>
      {message && <p className={styles.error} role="alert">{message}</p>}
    </div>
  );
};

export default GatewayPrivacyImportPanel;
