import React, { useEffect, useMemo, useState } from 'react';
import { Form, Modal, Select, Switch, message } from 'antd';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import TomlEditor from '@/components/common/TomlEditor';
import {
  COMMON_CONFIG_FORM_EDITOR_HEIGHT,
  STANDARD_FORM_MODAL_WIDTH,
} from '@/components/common/modalLayout';
import type { KimiCommonConfig, KimiCommonConfigInput } from '@/types/kimi';
import { buildKimiCommonConfigSubmitValues } from '../utils/commonConfigForm';
import {
  KIMI_SECONDARY_MODEL_PRIMARY_KEY,
  applyKimiSecondaryModelToml,
  emptyKimiSecondaryModelConfig,
  parseKimiSecondaryModelConfig,
  validateKimiSecondaryModelConfig,
  type KimiSecondaryModelConfig,
} from '../utils/secondaryModelForm';

interface KimiCommonConfigModalProps {
  open: boolean;
  config: KimiCommonConfig | null;
  /** Model alias keys the current provider declares, offered as pool options. */
  modelAliasKeys?: string[];
  onCancel: () => void;
  onSubmit: (config: KimiCommonConfigInput) => Promise<void>;
}

const KimiCommonConfigModal: React.FC<KimiCommonConfigModalProps> = ({
  open,
  config,
  // Deliberately no `= []` default: `undefined` means the applied catalog is
  // unknown and the swarm validator must skip the resolvability check; a
  // default would coerce it back to "known empty" and block every save.
  modelAliasKeys,
  onCancel,
  onSubmit,
}) => {
  const { t } = useTranslation();
  const [submitting, setSubmitting] = React.useState(false);
  const [activeTab, setActiveTab] = useState('general');
  // Both tabs hold plain controlled state rather than antd Form fields: the
  // TOML is a raw string with no validation, and keeping it out of the Form
  // store removes any dependence on inactive tab panes staying mounted.
  const [toml, setToml] = useState('');
  const [swarmConfig, setSwarmConfig] = useState<KimiSecondaryModelConfig>(
    emptyKimiSecondaryModelConfig,
  );
  const swarmForce = swarmConfig.force;

  useEffect(() => {
    if (!open) {
      return;
    }
    const stored = config?.config ?? '';
    setToml(stored);
    setSwarmConfig(parseKimiSecondaryModelConfig(stored));
    setActiveTab('general');
  }, [config, open]);

  // Pool options come from the applied provider's catalog; a key already stored
  // in the pool must stay selectable even when the catalog no longer lists it.
  const poolOptions = useMemo(() => {
    const keys = new Set<string>(modelAliasKeys ?? []);
    for (const model of swarmConfig.models) {
      if (model.trim()) {
        keys.add(model.trim());
      }
    }
    keys.delete(KIMI_SECONDARY_MODEL_PRIMARY_KEY);
    return [...keys].map((key) => ({ value: key, label: key }));
  }, [modelAliasKeys, swarmConfig.models]);

  const handleOk = async () => {
    const swarmError = validateKimiSecondaryModelConfig(swarmConfig, modelAliasKeys);
    if (swarmError) {
      setActiveTab('swarm');
      message.error(t(`kimi.commonConfig.swarmError.${swarmError}`));
      return;
    }
    try {
      setSubmitting(true);
      // The swarm form owns `[secondary_model]`; every other line of the free
      // TOML stays byte-identical (see applyKimiSecondaryModelToml).
      const merged = applyKimiSecondaryModelToml(toml, swarmConfig);
      await onSubmit(buildKimiCommonConfigSubmitValues(merged));
    } catch (error) {
      // Tauri invoke rejections are plain strings, not Error instances.
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setSubmitting(false);
    }
  };

  const generalTab = (
    <TomlEditor
      value={toml}
      onChange={setToml}
      height={COMMON_CONFIG_FORM_EDITOR_HEIGHT}
      resizable={false}
      placeholder={t('kimi.commonConfig.description')}
    />
  );

  const swarmTab = (
    <Form layout="vertical">
      <InlineNotice
        type="info"
        title={t('kimi.commonConfig.swarmHint')}
        style={{ marginBottom: 16 }}
      />

      <Form.Item
        label={t('kimi.commonConfig.swarmDefaultModel')}
        extra={t('kimi.commonConfig.swarmDefaultModelHint')}
      >
        <Select
          showSearch
          allowClear
          placeholder={t('kimi.commonConfig.swarmDefaultModelPlaceholder')}
          value={swarmConfig.defaultModel || undefined}
          options={poolOptions}
          onChange={(value) =>
            setSwarmConfig((current) => ({ ...current, defaultModel: value ?? '' }))
          }
        />
      </Form.Item>

      <Form.Item
        label={t('kimi.commonConfig.swarmForce')}
        extra={t('kimi.commonConfig.swarmForceHint')}
      >
        <Switch
          checked={swarmConfig.force}
          onChange={(checked) =>
            setSwarmConfig((current) => ({
              ...current,
              force: checked,
              // force and the pool are mutually exclusive in the CLI schema, so
              // enabling force clears the pool instead of failing on save.
              models: checked ? [] : current.models,
            }))
          }
        />
      </Form.Item>

      <Form.Item
        label={t('kimi.commonConfig.swarmModels')}
        extra={t('kimi.commonConfig.swarmModelsHint')}
      >
        <Select
          mode="multiple"
          allowClear
          disabled={swarmForce}
          placeholder={t('kimi.commonConfig.swarmModelsPlaceholder')}
          value={swarmConfig.models}
          options={poolOptions}
          onChange={(value: string[]) =>
            setSwarmConfig((current) => ({ ...current, models: value }))
          }
        />
      </Form.Item>

      <InlineNotice type="warning" title={t('kimi.commonConfig.swarmGatewayNote')} />
    </Form>
  );

  return (
    <Modal
      open={open}
      title={t('kimi.commonConfig.title')}
      onOk={() => void handleOk()}
      onCancel={onCancel}
      confirmLoading={submitting}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      destroyOnHidden
    >
      <SegmentedTabs<string>
        role="tablist"
        ariaLabel={t('kimi.commonConfig.title')}
        value={activeTab}
        options={[
          { value: 'general', label: t('kimi.commonConfig.tabGeneral') },
          { value: 'swarm', label: t('kimi.commonConfig.tabSwarm') },
        ]}
        onChange={setActiveTab}
      />
      <div style={{ marginTop: 12 }}>{activeTab === 'general' ? generalTab : swarmTab}</div>
    </Modal>
  );
};

export default KimiCommonConfigModal;
