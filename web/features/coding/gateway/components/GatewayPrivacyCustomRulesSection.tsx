import React from 'react';
import { Button, Input, InputNumber, Select, Switch, Tooltip } from 'antd';
import { Plus, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import type { GatewayPrivacyCustomRule } from '@/services/gatewayPrivacyApi';
import {
  customRulesToJson,
  parseCustomRulesJson,
  type CustomRuleImportFailure,
} from '../utils/gatewayPrivacyDraft';
import GatewayPrivacyImportPanel from './GatewayPrivacyImportPanel';
import GatewayPrivacyTransferButtons from './GatewayPrivacyTransferButtons';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  rules: GatewayPrivacyCustomRule[];
  disabled: boolean;
  onCopyText: (text: string) => Promise<void>;
  onChange: (rules: GatewayPrivacyCustomRule[]) => void;
}

const GatewayPrivacyCustomRulesSection: React.FC<Props> = ({
  rules,
  disabled,
  onCopyText,
  onChange,
}) => {
  const { t } = useTranslation();
  const [importOpen, setImportOpen] = React.useState(false);
  const [importError, setImportError] = React.useState<string | null>(null);

  const importFieldLabel = (
    reason: Extract<CustomRuleImportFailure, { index: number }>['reason'],
  ): string => {
    switch (reason) {
      case 'notObject': return t('gateway.privacy.import.field.object');
      case 'id': return t('gateway.privacy.import.field.id');
      case 'name': return t('gateway.privacy.import.field.name');
      case 'enabled': return t('gateway.privacy.import.field.enabled');
      case 'kind': return t('gateway.privacy.import.field.kind');
      case 'pattern': return t('gateway.privacy.import.field.pattern');
      case 'value_kind': return t('gateway.privacy.import.field.value_kind');
      case 'priority': return t('gateway.privacy.import.field.priority');
    }
  };

  const describeFailure = (failure: CustomRuleImportFailure): string => {
    if (failure.reason === 'invalidJson') {
      return t('gateway.privacy.import.invalidJson', { error: failure.message });
    }
    if (failure.reason === 'notArray') {
      return t('gateway.privacy.import.notArray');
    }
    return t('gateway.privacy.import.ruleInvalid', {
      index: failure.index + 1,
      field: importFieldLabel(failure.reason),
    });
  };

  const applyImport = (raw: string) => {
    const result = parseCustomRulesJson(raw);
    if (!result.ok) {
      setImportError(describeFailure(result.failure));
      return;
    }
    onChange([...rules, ...result.rules]);
    setImportError(null);
    setImportOpen(false);
  };

  return (
    <div className={styles.list}>
      <p className={styles.helper}>{t('gateway.privacy.regexHint')}</p>
      <GatewayPrivacyTransferButtons
        disabled={disabled}
        copyDisabled={rules.length === 0}
        importOpen={importOpen}
        onCopy={() => { void onCopyText(customRulesToJson(rules)); }}
        onToggleImport={() => {
          setImportError(null);
          setImportOpen((open) => !open);
        }}
      />
      {importOpen && (
        <GatewayPrivacyImportPanel
          hint={t('gateway.privacy.customImportHint')}
          placeholder={t('gateway.privacy.import.rulesPlaceholder')}
          applyLabel={t('gateway.privacy.transfer.apply')}
          error={importError}
          disabled={disabled}
          onApply={applyImport}
          onCancel={() => {
            setImportError(null);
            setImportOpen(false);
          }}
        />
      )}
      {rules.length === 0 && <p className={styles.empty}>{t('gateway.privacy.noRules')}</p>}
      {rules.map((rule, index) => {
        const update = (patch: Partial<GatewayPrivacyCustomRule>) => onChange(
          rules.map((item) => item.id === rule.id ? { ...item, ...patch } : item),
        );
        return (
          <div className={styles.rule} key={rule.id}>
            <div className={styles.ruleToolbar}>
              <Switch
                size="small"
                aria-label={t('gateway.privacy.ruleEnabled', { index: index + 1 })}
                checked={rule.enabled}
                disabled={disabled}
                onChange={(enabled) => update({ enabled })}
              />
              <Input
                aria-label={t('gateway.privacy.ruleName')}
                placeholder={t('gateway.privacy.ruleName')}
                value={rule.name}
                disabled={disabled}
                maxLength={200}
                onChange={(event) => update({ name: event.target.value })}
              />
              <Tooltip title={t('gateway.privacy.remove')}>
                <Button
                  type="text"
                  aria-label={t('gateway.privacy.remove')}
                  disabled={disabled}
                  icon={<Trash2 size={14} aria-hidden="true" />}
                  onClick={() => onChange(rules.filter((item) => item.id !== rule.id))}
                />
              </Tooltip>
            </div>
            <div className={styles.ruleOptions}>
              <label className={styles.inlineField}>
                <span>{t('gateway.privacy.ruleKind')}</span>
                <Select
                  aria-label={t('gateway.privacy.ruleKind')}
                  value={rule.kind}
                  disabled={disabled}
                  onChange={(kind) => update({ kind: kind as GatewayPrivacyCustomRule['kind'] })}
                  options={[
                    { value: 'literal', label: t('gateway.privacy.literal') },
                    { value: 'regex', label: t('gateway.privacy.regex') },
                    { value: 'prefix', label: t('gateway.privacy.prefix') },
                  ]}
                />
              </label>
              <label className={styles.inlineField}>
                <span>{t('gateway.privacy.valueKind')}</span>
                <Input
                  aria-label={t('gateway.privacy.valueKind')}
                  placeholder={t('gateway.privacy.valueKindPlaceholder')}
                  value={rule.value_kind}
                  disabled={disabled}
                  maxLength={64}
                  onChange={(event) => update({ value_kind: event.target.value })}
                />
              </label>
              <label className={styles.inlineField}>
                <span>{t('gateway.privacy.priority')}</span>
                <Tooltip title={t('gateway.privacy.priorityHint')}>
                  <InputNumber
                    aria-label={t('gateway.privacy.priority')}
                    value={rule.priority}
                    disabled={disabled}
                    min={-1000}
                    max={1000}
                    precision={0}
                    onChange={(priority) => update({ priority: priority ?? 0 })}
                  />
                </Tooltip>
              </label>
            </div>
            <label className={styles.field}>
              <span>{t('gateway.privacy.pattern')}</span>
              <Input.TextArea
                rows={2}
                value={rule.pattern}
                disabled={disabled}
                maxLength={4096}
                onChange={(event) => update({ pattern: event.target.value })}
              />
            </label>
          </div>
        );
      })}
      <Button
        className={styles.actionButton}
        disabled={disabled || rules.length >= 100}
        icon={<Plus size={14} aria-hidden="true" />}
        onClick={() => onChange([...rules, {
          id: crypto.randomUUID(),
          name: '',
          enabled: true,
          kind: 'literal',
          pattern: '',
          priority: 200,
          value_kind: 'CUSTOM',
        }])}
      >
        {t('gateway.privacy.addRule')}
      </Button>
    </div>
  );
};

export default GatewayPrivacyCustomRulesSection;
