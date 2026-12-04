import React from 'react';
import { Alert, Button } from 'antd';
import type { TFunction } from 'i18next';
import { useTranslation } from 'react-i18next';
import {
  revealGatewayPrivacyValues,
  type GatewayPrivacyDetail,
  type GatewayPrivacyHit,
} from '@/services/gatewayPrivacyApi';
import { privacyActionLabel, privacyKindLabel } from '../utils/gatewayPrivacyLabels';
import styles from './GatewayRequestPrivacyBlock.module.less';

interface Props {
  traceId: string;
  privacy: GatewayPrivacyDetail;
}

type RevealNotice = 'expired' | 'failed';

function privacyByLabel(by: GatewayPrivacyHit['by'], t: TFunction): string {
  switch (by) {
    case 'word': return t('gateway.privacy.detail.by.word');
    case 'known': return t('gateway.privacy.detail.by.known');
    case 'model': return t('gateway.privacy.detail.by.model');
    default: return t('gateway.privacy.detail.by.rule');
  }
}

/**
 * Privacy summary and hit list for one recorded request. Originals are fetched
 * only after an explicit click and stay in this component's local state.
 */
const GatewayRequestPrivacyBlock: React.FC<Props> = ({ traceId, privacy }) => {
  const { t } = useTranslation();
  const [originals, setOriginals] = React.useState<(string | null)[] | null>(null);
  const [revealing, setRevealing] = React.useState(false);
  const [notice, setNotice] = React.useState<RevealNotice | null>(null);
  const revealRequestRef = React.useRef(0);

  // The detail view also keys this component by trace id; this reset covers a
  // direct prop change and invalidates a reveal that is still in flight.
  React.useEffect(() => {
    revealRequestRef.current += 1;
    setOriginals(null);
    setNotice(null);
    setRevealing(false);
  }, [traceId]);

  const toggleOriginals = async () => {
    if (originals !== null) {
      revealRequestRef.current += 1;
      setOriginals(null);
      setNotice(null);
      return;
    }
    const requestId = revealRequestRef.current + 1;
    revealRequestRef.current = requestId;
    setRevealing(true);
    setNotice(null);
    try {
      const values = await revealGatewayPrivacyValues(traceId);
      if (revealRequestRef.current !== requestId) {
        return;
      }
      if (values === null) {
        setNotice('expired');
      } else {
        setOriginals(values);
      }
    } catch {
      if (revealRequestRef.current === requestId) {
        // Never clear originals already on screen because a later read failed.
        setNotice('failed');
      }
    } finally {
      if (revealRequestRef.current === requestId) {
        setRevealing(false);
      }
    }
  };

  // A re-routed request never masked anything, so the hit list and the reveal
  // action do not apply; show only why it reached the target model untouched.
  const routeToModel = privacy.route_to;
  if (routeToModel) {
    return (
      <div className={styles.block}>
        <div className={styles.summary}>
          <strong className={styles.summaryLine}>
            {t('gateway.privacy.detail.routeTo', { model: routeToModel })}
          </strong>
          <span className={styles.subtitle}>{t('gateway.privacy.detail.routeToHint')}</span>
        </div>
      </div>
    );
  }

  // A provider-level skip likewise has no hits or originals to show.
  const providerSkipped = privacy.provider_skipped;
  if (providerSkipped) {
    return (
      <div className={styles.block}>
        <div className={styles.summary}>
          <strong className={styles.summaryLine}>
            {t('gateway.privacy.detail.providerSkipped', { provider: providerSkipped })}
          </strong>
          <span className={styles.subtitle}>
            {t('gateway.privacy.detail.providerSkippedHint')}
          </span>
        </div>
      </div>
    );
  }

  return (
    <div className={styles.block}>
      <div className={styles.summary}>
        <strong className={styles.summaryLine}>
          {privacy.failed
            ? t('gateway.privacy.detail.failed')
            : t('gateway.privacy.detail.applied', {
              matched: privacy.matched_values,
              restored: privacy.restored_values,
            })}
        </strong>
        {privacy.warned_values > 0 && (
          <span className={styles.subtitle}>
            {t('gateway.privacy.testWarned', { count: privacy.warned_values })}
          </span>
        )}
        {privacy.blocked && (
          <span className={styles.subtitle}>{t('gateway.privacy.testBlocked')}</span>
        )}
        {Object.keys(privacy.rules).length > 0 && (
          <span className={styles.subtitle}>
            {t('gateway.privacy.detail.rules', {
              rules: Object.entries(privacy.rules)
                .map(([rule, count]) => `${rule} (${count})`)
                .join(', '),
            })}
          </span>
        )}
        {privacy.log_redacted && (
          <span className={styles.subtitle}>{t('gateway.privacy.detail.logs')}</span>
        )}
      </div>

      {privacy.hits.length > 0 && (
        <div className={styles.hitSection}>
          <div className={styles.hitHeading}>
            {t('gateway.privacy.detail.hits', { count: privacy.hits.length })}
          </div>
          <div className={styles.hitList}>
            {privacy.hits.map((hit, index) => {
              const original = originals === null ? null : originals[index] ?? null;
              return (
                <div className={styles.hitRow} key={`${hit.kind}-${hit.rule_id}-${index}`}>
                  <div className={styles.hitMeta}>
                    <span className={styles.hitKind}>{privacyKindLabel(hit.kind, t)}</span>
                    <span>{privacyActionLabel(hit.action, t)}</span>
                    <span>{privacyByLabel(hit.by, t)}</span>
                    <span className={styles.hitLength}>
                      {t('gateway.privacy.detail.length', { count: hit.original_len })}
                    </span>
                  </div>
                  <code className={styles.hitPreview} title={hit.rule_id || undefined}>
                    {hit.preview}
                  </code>
                  {hit.placeholder && (
                    <code
                      className={styles.hitPlaceholder}
                      aria-label={t('gateway.privacy.detail.placeholder')}
                      title={hit.placeholder}
                    >
                      {hit.placeholder}
                    </code>
                  )}
                  {originals !== null && (
                    <div className={styles.originalRow}>
                      <span className={styles.originalLabel}>
                        {t('gateway.privacy.detail.original')}
                      </span>
                      <code className={original === null ? styles.hitUnavailable : styles.hitOriginal}>
                        {original ?? t('gateway.privacy.detail.originalUnavailable')}
                      </code>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
          {privacy.matched_values + privacy.warned_values > privacy.hits.length && (
            <span className={styles.subtitle}>
              {t('gateway.privacy.testHitLimit', { shown: privacy.hits.length })}
            </span>
          )}
          <div className={styles.revealRow}>
            <Button size="small" loading={revealing} onClick={toggleOriginals}>
              {originals === null
                ? t('gateway.privacy.detail.showOriginals')
                : t('gateway.privacy.detail.hideOriginals')}
            </Button>
          </div>
          <span className={styles.hint}>{t('gateway.privacy.detail.revealHint')}</span>
          {notice === 'expired' && (
            <Alert type="warning" showIcon title={t('gateway.privacy.detail.revealExpired')} />
          )}
          {notice === 'failed' && (
            <Alert type="error" showIcon title={t('gateway.privacy.detail.revealFailed')} />
          )}
        </div>
      )}
    </div>
  );
};

export default GatewayRequestPrivacyBlock;
