import React from 'react';
import { Divider, Form, Tag } from 'antd';
import { useTranslation } from 'react-i18next';
import ModelPresetSearchPanel from '@/components/common/ModelPresetSearchPanel';
import {
  PRESET_MODELS,
  getPresetModelsVersion,
  subscribePresetModels,
  type PresetModel,
} from '@/constants/presetModels';
import { buildModelPresetGroups, type ModelPresetGroupsResult } from './modelPresetGroups';

/**
 * Subscribe to preset catalog updates and split the catalog into the primary
 * protocol group plus the remaining groups.
 */
export const useModelPresetGroups = (
  primaryNpmTypes?: string | readonly string[],
): ModelPresetGroupsResult => {
  const presetModelsVersion = React.useSyncExternalStore(
    subscribePresetModels,
    getPresetModelsVersion,
    getPresetModelsVersion,
  );
  const primaryKey = typeof primaryNpmTypes === 'string'
    ? primaryNpmTypes
    : (primaryNpmTypes ?? []).join('\u0000');
  return React.useMemo(
    () => buildModelPresetGroups(PRESET_MODELS, primaryNpmTypes),
    [presetModelsVersion, primaryKey],
  );
};

interface ModelPresetTriggerProps {
  expanded: boolean;
  onToggle: () => void;
  visible?: boolean;
  label?: string;
}

/** Right-side link that toggles the preset dropdown next to a model ID field. */
export const ModelPresetTrigger: React.FC<ModelPresetTriggerProps> = ({
  expanded,
  onToggle,
  visible = true,
  label,
}) => {
  const { t } = useTranslation();
  if (!visible) {
    return null;
  }
  const resolvedLabel = label ?? t('common.model.selectPreset');
  return (
    <a
      style={{
        flexShrink: 0,
        fontSize: 12,
        fontWeight: 500,
        color: 'var(--ant-color-text-secondary)',
        cursor: 'pointer',
        userSelect: 'none',
        whiteSpace: 'nowrap',
      }}
      onClick={onToggle}
    >
      {resolvedLabel}{expanded ? ' ▴' : ' ▾'}
    </a>
  );
};

const PRESET_TAG_STYLE: React.CSSProperties = {
  cursor: 'pointer',
  transition: 'all 0.2s',
  marginInlineEnd: 0,
};

interface ModelPresetDropdownProps {
  expanded: boolean;
  primaryPresets: PresetModel[];
  otherPresets?: PresetModel[];
  preferredNpm?: string;
  onSelect: (preset: PresetModel) => void;
  otherPresetsLabel?: string;
  maxHeight?: number;
}

/**
 * Searchable preset picker: curated primary presets first, the remaining SDK
 * groups below a divider. Renders nothing while collapsed or when the catalog
 * has no presets.
 */
export const ModelPresetDropdown: React.FC<ModelPresetDropdownProps> = ({
  expanded,
  primaryPresets,
  otherPresets = [],
  preferredNpm,
  onSelect,
  otherPresetsLabel,
  maxHeight = 200,
}) => {
  const { t } = useTranslation();
  if (!expanded || (primaryPresets.length === 0 && otherPresets.length === 0)) {
    return null;
  }
  const resolvedOtherPresetsLabel = otherPresetsLabel ?? t('common.model.otherPresets');
  return (
    <Form.Item style={{ marginTop: -8 }}>
      <ModelPresetSearchPanel preferredNpm={preferredNpm} onSelect={onSelect}>
        {/* Capped and scrollable: the catalogue is over 100 entries, and letting
            it run the full height pushed every other field below the fold. */}
        <div style={{ maxHeight, overflowY: 'auto', paddingRight: 4 }}>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            {primaryPresets.map((preset) => (
              <Tag
                key={preset.id}
                style={PRESET_TAG_STYLE}
                onClick={() => onSelect(preset)}
              >
                {preset.name}
              </Tag>
            ))}
          </div>
          {otherPresets.length > 0 && (
            <>
              <Divider style={{ margin: '12px 0', fontSize: 12, color: 'var(--color-text-tertiary)' }}>
                {resolvedOtherPresetsLabel}
              </Divider>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
                {otherPresets.map((preset) => (
                  <Tag
                    key={preset.id}
                    style={PRESET_TAG_STYLE}
                    onClick={() => onSelect(preset)}
                  >
                    {preset.name}
                  </Tag>
                ))}
              </div>
            </>
          )}
        </div>
      </ModelPresetSearchPanel>
    </Form.Item>
  );
};

export default ModelPresetDropdown;
