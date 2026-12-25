import React from 'react';
import { Switch } from 'antd';
import { useTranslation } from 'react-i18next';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import type { GatewayPrivacyAction } from '@/services/gatewayPrivacyApi';
import {
  availablePrivacyKinds,
  type GatewayPrivacyPolicyDraft,
} from '../utils/gatewayPrivacyDraft';
import { privacyActionLabel, privacyKindLabel } from '../utils/gatewayPrivacyLabels';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  draft: GatewayPrivacyPolicyDraft;
  disabled: boolean;
  onChangeActions: (actions: Record<string, GatewayPrivacyAction>) => void;
  onChangeNotify: (notify: boolean) => void;
}

const GatewayPrivacyActionsSection: React.FC<Props> = ({
  draft,
  disabled,
  onChangeActions,
  onChangeNotify,
}) => {
  const { t } = useTranslation();
  const kinds = availablePrivacyKinds(draft);
  const actions: GatewayPrivacyAction[] = ['mask', 'warn', 'block'];

  const updateKind = (kind: string, action: GatewayPrivacyAction) => {
    const next = { ...draft.actions };
    if (action === 'mask') {
      delete next[kind];
    } else {
      next[kind] = action;
    }
    onChangeActions(next);
  };

  return (
    <div className={styles.list}>
      <p className={styles.helper}>{t('gateway.privacy.actions.hint')}</p>
      {kinds.length === 0 && <p className={styles.empty}>{t('gateway.privacy.actions.empty')}</p>}
      {kinds.map((kind) => {
        const label = privacyKindLabel(kind, t);
        return (
          <div key={kind} className={styles.actionRow} data-privacy-kind={kind}>
            <span className={styles.actionName} title={kind}>
              <span className={styles.actionKind}>{label}</span>
              {label !== kind && <span className={styles.actionCode}>{kind}</span>}
            </span>
            <SegmentedTabs<GatewayPrivacyAction>
              className={styles.actionSegmented}
              ariaLabel={t('gateway.privacy.actions.control', { kind: label })}
              value={draft.actions[kind] ?? 'mask'}
              disabled={disabled}
              options={actions.map((action) => ({
                value: action,
                label: privacyActionLabel(action, t),
              }))}
              onChange={(value) => updateKind(kind, value)}
            />
          </div>
        );
      })}
      <div className={`${styles.optionRow} ${styles.sectionDivider}`}>
        <div className={styles.grow}>
          <span id="privacy-notify-masked">{t('gateway.privacy.actions.notify')}</span>
          <p className={styles.helper}>{t('gateway.privacy.actions.notifyHint')}</p>
        </div>
        <Switch
          size="small"
          aria-labelledby="privacy-notify-masked"
          disabled={disabled}
          checked={draft.notify_masked}
          onChange={onChangeNotify}
        />
      </div>
    </div>
  );
};

export default GatewayPrivacyActionsSection;
