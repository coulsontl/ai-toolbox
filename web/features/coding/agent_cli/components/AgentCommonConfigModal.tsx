import React from 'react';
import { App, Button, Modal, Spin } from '@/ui';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import JsonEditor from '@/components/common/JsonEditor';
import {
  COMMON_CONFIG_EDITOR_HEIGHT,
  STANDARD_FORM_MODAL_WIDTH,
} from '@/components/common/modalLayout';
import { isJsonObject } from '@/utils/json';
import { getAgentCommonConfig, saveAgentCommonConfig } from '@/services/pluginAgentsApi';

export interface AgentCommonConfigModalProps {
  open: boolean;
  onClose: () => void;
  agentId: string;
  onSaved: () => void;
}

/**
 * 插件版 agent 的通用配置编辑器。
 *
 * `plugins_cli_common_config_get` 已经把网关接管的字段隐藏掉，所以这里拿到的
 * 对象可以原样交给 `JsonEditor`；保存同样只写这些字段，后端负责把其余部分
 * 与现有配置合并。
 */
const AgentCommonConfigModal: React.FC<AgentCommonConfigModalProps> = ({
  open,
  onClose,
  agentId,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();
  const [loading, setLoading] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [configValue, setConfigValue] = React.useState<unknown>({});
  const [loadError, setLoadError] = React.useState('');

  const loadConfig = React.useCallback(async () => {
    setLoading(true);
    setLoadError('');
    try {
      const config = await getAgentCommonConfig(agentId);
      setConfigValue(config.value ?? {});
    } catch (error) {
      setLoadError(t('agentCli.commonConfigLoadFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      setLoading(false);
    }
  }, [agentId, t]);

  React.useEffect(() => {
    if (open) {
      void loadConfig();
    }
  }, [open, loadConfig]);

  const handleSave = async () => {
    if (!isJsonObject(configValue)) {
      message.error(t('agentCli.commonConfigInvalidJson'));
      return;
    }
    setSaving(true);
    try {
      await saveAgentCommonConfig(agentId, configValue);
      message.success(t('common.success'));
      onSaved();
      onClose();
    } catch (error) {
      message.error(t('agentCli.commonConfigSaveFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open}
      title={t('agentCli.commonConfigTitle')}
      onCancel={onClose}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      destroyOnHidden
      footer={[
        <Button key="cancel" onClick={onClose}>
          {t('common.cancel')}
        </Button>,
        <Button
          key="save"
          type="primary"
          loading={saving}
          disabled={loading || Boolean(loadError)}
          onClick={() => void handleSave()}
        >
          {t('common.save')}
        </Button>,
      ]}
    >
      {loadError ? (
        // A blocking failure replaces the editor, so it stays above it: there
        // is nothing below to explain.
        <InlineNotice
          type="error"
          title={loadError}
          action={(
            <Button size="small" onClick={() => void loadConfig()}>
              {t('common.retry')}
            </Button>
          )}
        />
      ) : (
        <>
          <Spin spinning={loading}>
            <JsonEditor
              value={configValue}
              onChange={(value) => setConfigValue(value)}
              mode="text"
              height={COMMON_CONFIG_EDITOR_HEIGHT}
              resizable={false}
            />
          </Spin>
          {/* Non-blocking explanation belongs below what it explains; above
              the editor it reads as a banner to dismiss (SOP §4.0.2). */}
          <InlineNotice
            type="info"
            style={{ marginTop: 12 }}
            title={t('agentCli.commonConfigDescription')}
          />
        </>
      )}
    </Modal>
  );
};

export default AgentCommonConfigModal;
