import React from 'react';
import { Button, Switch, Tag } from '@/ui';
import { RefreshCw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  getGatewayPrivacyModelCatalog,
  type GatewayPrivacyRulePack,
  type GatewayPrivacyRulePackCategory,
} from '@/services/gatewayPrivacyApi';
import styles from './GatewayPrivacySettings.module.less';

interface Props {
  switches: Record<string, boolean>;
  disabled: boolean;
  onChange: (switches: Record<string, boolean>) => void;
}

/** Pick localized text with the backend's language fallback order. */
export function pickPrivacyLocalized(
  values: Record<string, string> | null | undefined,
  fallback: string,
  language: string,
): string {
  if (!values) return fallback;
  const languageValue = values[language];
  if (typeof languageValue === 'string' && languageValue.trim()) return languageValue;
  const baseLanguage = language.split('-')[0];
  if (baseLanguage) {
    const baseValue = values[baseLanguage];
    if (typeof baseValue === 'string' && baseValue.trim()) return baseValue;
  }
  const english = values.en;
  if (typeof english === 'string' && english.trim()) return english;
  for (const key of Object.keys(values).sort()) {
    const value = values[key];
    if (typeof value === 'string' && value.trim()) return value;
  }
  return fallback;
}

const categoryElementId = (packId: string, category: GatewayPrivacyRulePackCategory) =>
  `privacy-rule-category-${packId}-${category.id}`.replace(/[^A-Za-z0-9_-]/g, '-');

const GatewayPrivacyRulePacksSection: React.FC<Props> = ({ switches, disabled, onChange }) => {
  const { t, i18n } = useTranslation();
  const language = i18n.language || 'en';
  const [packs, setPacks] = React.useState<GatewayPrivacyRulePack[] | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [error, setError] = React.useState<string | null>(null);
  const mounted = React.useRef(true);

  const readCatalog = React.useCallback(async () => {
    setLoading(true);
    try {
      const catalog = await getGatewayPrivacyModelCatalog();
      if (!mounted.current) return;
      setPacks(catalog.rulePacks ?? []);
      setError(null);
    } catch (catalogError) {
      if (!mounted.current) return;
      setError(String(catalogError));
    } finally {
      if (mounted.current) setLoading(false);
    }
  }, []);

  React.useEffect(() => {
    mounted.current = true;
    void readCatalog();
    return () => { mounted.current = false; };
  }, [readCatalog]);

  const refresh = () => {
    if (disabled) return;
    void readCatalog();
  };

  const toggleCategory = (categoryId: string, on: boolean) => {
    onChange({ ...switches, [categoryId]: on });
  };

  return (
    <div className={styles.list}>
      <div className={styles.modelHeading}>
        <span className={styles.label}>{t('gateway.privacy.rulePacks.title')}</span>
        <p className={styles.helper}>{t('gateway.privacy.rulePacks.description')}</p>
      </div>

      <div className={styles.toolbar}>
        <Button
          size="small"
          icon={<RefreshCw size={12} aria-hidden="true" />}
          disabled={disabled}
          loading={loading}
          onClick={refresh}
        >
          {t('gateway.privacy.rulePacks.refresh')}
        </Button>
      </div>

      {error && (
        <InlineNotice
          type="error"
          title={t('gateway.privacy.rulePacks.catalogFailed', { error })}
          action={(
            <Button size="small" disabled={disabled} onClick={refresh}>
              {t('gateway.privacy.retry')}
            </Button>
          )}
        />
      )}

      {loading && packs === null && (
        <p className={styles.helper}>{t('gateway.privacy.loading')}</p>
      )}

      {packs !== null && packs.length === 0 && (
        <p className={styles.helper}>{t('gateway.privacy.rulePacks.empty')}</p>
      )}

      {(packs ?? []).map((pack, index) => {
        const packName = pickPrivacyLocalized(pack.name, pack.pluginName || pack.id, language);
        const packSummary = pickPrivacyLocalized(pack.summary, '', language);
        const sourceName = pack.pluginName || pack.pluginId || pack.id;
        return (
          <div
            key={pack.id}
            className={`${styles.rulePack} ${index > 0 ? styles.sectionDivider : ''}`}
          >
            <div className={styles.rulePackHeader}>
              <div className={styles.grow}>
                <div className={styles.modelNameRow}>
                  <span className={styles.modelNameValue}>{packName}</span>
                  <Tag color="blue">
                    {t('gateway.privacy.model.pluginSource', { name: sourceName })}
                  </Tag>
                </div>
                {packSummary && <p className={styles.helper}>{packSummary}</p>}
              </div>
            </div>
            <div
              className={styles.rulePackCategories}
              role="group"
              aria-label={packName}
            >
              {(pack.categories ?? []).map((category) => {
                const labelId = categoryElementId(pack.id, category);
                const categoryName = pickPrivacyLocalized(category.name, category.label, language);
                const categorySummary = pickPrivacyLocalized(category.summary, '', language);
                const checked = switches[category.id] ?? category.on;
                return (
                  <div key={category.id} className={styles.optionRow}>
                    <div className={styles.grow}>
                      <span id={labelId} className={styles.actionKind}>{categoryName}</span>
                      <p className={styles.helper}>
                        {t('gateway.privacy.rulePacks.kind', { label: category.label })}
                      </p>
                      {categorySummary && <p className={styles.helper}>{categorySummary}</p>}
                    </div>
                    <Switch
                      size="small"
                      aria-labelledby={labelId}
                      checked={checked}
                      disabled={disabled}
                      onChange={(on) => toggleCategory(category.id, on)}
                    />
                  </div>
                );
              })}
            </div>
          </div>
        );
      })}
    </div>
  );
};

export default GatewayPrivacyRulePacksSection;
