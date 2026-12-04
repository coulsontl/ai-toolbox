import React from 'react';
import { Switch } from 'antd';
import { useTranslation } from 'react-i18next';
import styles from './GatewayPrivacySettings.module.less';

interface BuiltinRule {
  id: string;
  label: string;
  hint: string;
}

const BUILTINS: readonly BuiltinRule[] = [
  { id: 'credentials', label: 'gateway.privacy.builtins.credentials', hint: 'gateway.privacy.builtins.credentialsHint' },
  { id: 'private_keys', label: 'gateway.privacy.builtins.privateKeys', hint: 'gateway.privacy.builtins.privateKeysHint' },
  { id: 'passwords', label: 'gateway.privacy.builtins.passwords', hint: 'gateway.privacy.builtins.passwordsHint' },
  { id: 'connection_strings', label: 'gateway.privacy.builtins.connections', hint: 'gateway.privacy.builtins.connectionsHint' },
  { id: 'email', label: 'gateway.privacy.builtins.email', hint: 'gateway.privacy.builtins.emailHint' },
  { id: 'ip', label: 'gateway.privacy.builtins.ip', hint: 'gateway.privacy.builtins.ipHint' },
];

const PERSONAL_BUILTINS: readonly BuiltinRule[] = [
  { id: 'phone', label: 'gateway.privacy.builtins.phone', hint: 'gateway.privacy.builtins.phoneHint' },
  { id: 'id_card', label: 'gateway.privacy.builtins.idCard', hint: 'gateway.privacy.builtins.idCardHint' },
  { id: 'bank_card', label: 'gateway.privacy.builtins.bankCard', hint: 'gateway.privacy.builtins.bankCardHint' },
  { id: 'ssn', label: 'gateway.privacy.builtins.ssn', hint: 'gateway.privacy.builtins.ssnHint' },
  { id: 'passport', label: 'gateway.privacy.builtins.passport', hint: 'gateway.privacy.builtins.passportHint' },
  { id: 'iban', label: 'gateway.privacy.builtins.iban', hint: 'gateway.privacy.builtins.ibanHint' },
  { id: 'birthday', label: 'gateway.privacy.builtins.birthday', hint: 'gateway.privacy.builtins.birthdayHint' },
  { id: 'mac', label: 'gateway.privacy.builtins.mac', hint: 'gateway.privacy.builtins.macHint' },
  { id: 'serial', label: 'gateway.privacy.builtins.serial', hint: 'gateway.privacy.builtins.serialHint' },
  { id: 'username', label: 'gateway.privacy.builtins.username', hint: 'gateway.privacy.builtins.usernameHint' },
  { id: 'hostname', label: 'gateway.privacy.builtins.hostname', hint: 'gateway.privacy.builtins.hostnameHint' },
  { id: 'bucket', label: 'gateway.privacy.builtins.bucket', hint: 'gateway.privacy.builtins.bucketHint' },
];

interface Props {
  builtins: string[];
  keepKeyShape: boolean;
  disabled: boolean;
  onChange: (builtins: string[]) => void;
  onKeepKeyShapeChange: (keepKeyShape: boolean) => void;
}

const GatewayPrivacyBuiltinSection: React.FC<Props> = ({
  builtins,
  keepKeyShape,
  disabled,
  onChange,
  onKeepKeyShapeChange,
}) => {
  const { t } = useTranslation();

  const renderRules = (rules: readonly BuiltinRule[]) => rules.map((rule) => (
    <div key={rule.id} className={styles.row}>
      <div className={styles.grow}>
        <span id={`privacy-builtin-${rule.id}`}>{t(rule.label)}</span>
        <p className={styles.helper}>{t(rule.hint)}</p>
      </div>
      <Switch
        size="small"
        aria-labelledby={`privacy-builtin-${rule.id}`}
        disabled={disabled}
        checked={builtins.includes(rule.id)}
        onChange={(enabled) => onChange(
          enabled
            ? [...builtins, rule.id]
            : builtins.filter((id) => id !== rule.id),
        )}
      />
    </div>
  ));

  return (
    <div className={styles.list}>
      {renderRules(BUILTINS)}
      <div className={`${styles.optionRow} ${styles.sectionDivider}`}>
        <span className={styles.label}>{t('gateway.privacy.builtins.personal')}</span>
      </div>
      {renderRules(PERSONAL_BUILTINS)}
      <div className={`${styles.optionRow} ${styles.sectionDivider}`}>
        <div className={styles.grow}>
          <span id="privacy-keep-key-shape">{t('gateway.privacy.shape.title')}</span>
          <p className={styles.helper}>{t('gateway.privacy.shape.hint')}</p>
        </div>
        <Switch
          size="small"
          aria-labelledby="privacy-keep-key-shape"
          disabled={disabled}
          checked={keepKeyShape}
          onChange={onKeepKeyShapeChange}
        />
      </div>
    </div>
  );
};

export default GatewayPrivacyBuiltinSection;
