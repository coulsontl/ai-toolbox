import React from 'react';
import { Input, Tag, Tooltip, Typography } from 'antd';
import { useTranslation } from 'react-i18next';
import {
  getPresetModelsVersion,
  searchCatalogPresetModels,
  subscribePresetModels,
  type CatalogPresetModel,
  type PresetModel,
} from '@/constants/presetModels';

const { Text } = Typography;

interface ModelPresetSearchPanelProps {
  /** Curated preset shortcuts rendered while the search box is empty. */
  children: React.ReactNode;
  /** Preferred npm SDK type used to rank full-catalog matches. */
  preferredNpm?: string;
  /** Called when a search result preset is clicked. */
  onSelect: (preset: PresetModel) => void;
  /** Maximum number of search results to render. */
  limit?: number;
}

const formatContextLimit = (limit: number): string => {
  if (limit >= 1_000_000) {
    return `${Number((limit / 1_000_000).toFixed(1))}M`;
  }
  if (limit >= 1_000) {
    return `${Number((limit / 1_000).toFixed(1))}K`;
  }
  return String(limit);
};

const getCatalogProviderId = (preset: PresetModel): string | undefined => {
  const providerId = (preset as Partial<CatalogPresetModel>).providerId;
  return typeof providerId === 'string' && providerId ? providerId : undefined;
};

/**
 * Search bar + full-catalog results for model preset pickers.
 *
 * While the search box is empty the curated `preset_models.json` shortcuts
 * stay untouched (passed as `children`); typing searches the curated list plus
 * the full models.dev catalog.
 */
const ModelPresetSearchPanel: React.FC<ModelPresetSearchPanelProps> = ({
  children,
  preferredNpm,
  onSelect,
  limit = 24,
}) => {
  const { t } = useTranslation();
  const [keyword, setKeyword] = React.useState('');
  const catalogVersion = React.useSyncExternalStore(
    subscribePresetModels,
    getPresetModelsVersion,
    getPresetModelsVersion,
  );
  const trimmedKeyword = keyword.trim();
  const results = React.useMemo(
    () => (trimmedKeyword ? searchCatalogPresetModels(trimmedKeyword, preferredNpm, limit) : []),
    [trimmedKeyword, preferredNpm, limit, catalogVersion],
  );

  return (
    <div>
      <Input
        allowClear
        size="small"
        value={keyword}
        onChange={(event) => setKeyword(event.target.value)}
        placeholder={t('common.model.presetSearchPlaceholder')}
        aria-label={t('common.model.presetSearchPlaceholder')}
        style={{ marginBottom: 8 }}
      />
      {trimmedKeyword ? (
        results.length > 0 ? (
          <div
            style={{
              display: 'flex',
              flexWrap: 'wrap',
              gap: 8,
              maxHeight: 168,
              overflowY: 'auto',
              paddingRight: 4,
            }}
          >
            {results.map((preset) => {
              const providerId = getCatalogProviderId(preset);
              const hasContextLimit = typeof preset.contextLimit === 'number';
              return (
                <Tooltip
                  key={preset.id}
                  title={(
                    <div style={{ fontSize: 12 }}>
                      <div>{preset.id}</div>
                      {providerId && (
                        <div>{t('common.model.presetProvider', { provider: providerId })}</div>
                      )}
                      {hasContextLimit && (
                        <div>
                          {t('common.model.presetContextLimit', {
                            limit: formatContextLimit(preset.contextLimit as number),
                          })}
                        </div>
                      )}
                    </div>
                  )}
                >
                  <Tag
                    style={{ cursor: 'pointer', transition: 'all 0.2s', marginInlineEnd: 0 }}
                    onClick={() => onSelect(preset)}
                  >
                    {preset.name}
                  </Tag>
                </Tooltip>
              );
            })}
          </div>
        ) : (
          <Text type="secondary" style={{ fontSize: 12 }}>
            {t('common.model.presetSearchEmpty')}
          </Text>
        )
      ) : (
        children
      )}
    </div>
  );
};

export default ModelPresetSearchPanel;
