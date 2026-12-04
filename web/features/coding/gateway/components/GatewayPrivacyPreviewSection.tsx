import React from 'react';
import { Button, Input } from 'antd';
import { useTranslation } from 'react-i18next';
import type { GatewayPrivacyPreview } from '@/services/gatewayPrivacyApi';
import { privacyActionLabel, privacyKindLabel } from '../utils/gatewayPrivacyLabels';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  text: string;
  preview: GatewayPrivacyPreview | null;
  testing: boolean;
  disabled: boolean;
  onTextChange: (text: string) => void;
  onRun: () => void;
}

const GatewayPrivacyPreviewSection: React.FC<Props> = ({
  text,
  preview,
  testing,
  disabled,
  onTextChange,
  onRun,
}) => {
  const { t } = useTranslation();

  return (
    <div className={styles.list}>
      <p className={styles.helper}>{t('gateway.privacy.testHint')}</p>
      <Input.TextArea
        aria-label={t('gateway.privacy.testInput')}
        rows={5}
        value={text}
        disabled={disabled}
        maxLength={65536}
        onChange={(event) => onTextChange(event.target.value)}
      />
      <div>
        <Button
          className={styles.actionButton}
          loading={testing}
          disabled={disabled || text.length === 0}
          onClick={onRun}
        >
          {t('gateway.privacy.testRun')}
        </Button>
      </div>
      {preview && (
        <>
          <div className={styles.statusRow} role="status">
            <span>{t('gateway.privacy.testMatches', { count: preview.detail.matched_values })}</span>
            {preview.detail.warned_values > 0 && (
              <span className={styles.warnStatus}>
                {t('gateway.privacy.testWarned', { count: preview.detail.warned_values })}
              </span>
            )}
            {preview.detail.blocked && (
              <span className={styles.blockedStatus}>{t('gateway.privacy.testBlocked')}</span>
            )}
          </div>
          <div className={styles.previewGrid}>
            <label>
              <span>{t('gateway.privacy.redacted')}</span>
              <Input.TextArea readOnly rows={7} value={preview.redacted} />
            </label>
            <label>
              <span>{t('gateway.privacy.restored')}</span>
              <Input.TextArea readOnly rows={7} value={preview.restored} />
            </label>
          </div>
          <div className={styles.hitHeading}>{t('gateway.privacy.testHits')}</div>
          {preview.detail.hits.length === 0
            ? <p className={styles.empty}>{t('gateway.privacy.testNoHits')}</p>
            : (
              <div className={styles.hitList}>
                <div className={`${styles.hitRow} ${styles.hitHeader}`}>
                  <span>{t('gateway.privacy.testHitKind')}</span>
                  <span>{t('gateway.privacy.testHitAction')}</span>
                  <span>{t('gateway.privacy.testHitPreview')}</span>
                  <span>{t('gateway.privacy.testHitLength')}</span>
                </div>
                {preview.detail.hits.map((hit, index) => (
                  <div className={styles.hitRow} key={`${hit.kind}-${hit.rule_id}-${index}`}>
                    <span className={styles.hitCell} title={hit.rule_id || undefined}>
                      {privacyKindLabel(hit.kind, t)}
                    </span>
                    <span className={styles.hitCell}>{privacyActionLabel(hit.action, t)}</span>
                    <code className={`${styles.hitCell} ${styles.hitPreview}`}>{hit.preview}</code>
                    <span className={styles.hitLength}>{hit.original_len}</span>
                  </div>
                ))}
              </div>
            )}
          {preview.detail.matched_values > preview.detail.hits.length && (
            <p className={styles.helper}>
              {t('gateway.privacy.testHitLimit', { shown: preview.detail.hits.length })}
            </p>
          )}
        </>
      )}
    </div>
  );
};

export default GatewayPrivacyPreviewSection;
