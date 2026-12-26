import type { FC } from 'react';
import { Empty, Modal, Tabs, Typography } from 'antd';
import type { TabsProps } from 'antd';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import TomlEditor from '@/components/common/TomlEditor';
import {
  CONFIG_PREVIEW_MODAL_WIDTH,
  CONFIG_PREVIEW_TABS_EDITOR_HEIGHT,
} from '@/components/common/configPreviewLayout';
import type { GrokSettings } from '@/types/grok';

const { Text } = Typography;

export interface GrokConfigPreviewModalProps {
  open: boolean;
  onClose: () => void;
  title?: string;
  data: GrokSettings | null;
}

const GrokConfigPreviewModal: FC<GrokConfigPreviewModalProps> = ({
  open,
  onClose,
  title,
  data,
}) => {
  const { t } = useTranslation();

  const authValue = data?.auth ?? null;
  const configValue = data?.config ?? null;

  const items: TabsProps['items'] = [];

  if (configValue !== null) {
    items.push({
      key: 'config',
      label: t('grok.preview.configTomlTitle'),
      children: (
        <div style={{ padding: '4px 0' }}>
          <TomlEditor
            value={configValue ?? ''}
            readOnly
            height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT}
            resizable={false}
          />
        </div>
      ),
    });
  }

  if (authValue) {
    items.push({
      key: 'auth',
      label: t('grok.preview.authJsonTitle'),
      children: (
        <div style={{ padding: '4px 0' }}>
          <JsonEditor
            value={authValue}
            readOnly
            mode="text"
            height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT}
            resizable={false}
            showMainMenuBar={false}
            showStatusBar={false}
          />
        </div>
      ),
    });
  }

  const hasAny = items.length > 0;

  return (
    <Modal
      title={
        <span>
          {title || t('common.previewConfig')}{' '}
          <Text type="secondary" style={{ fontSize: 12, fontWeight: 'normal' }}>
            ({t('common.readOnly')})
          </Text>
        </span>
      }
      open={open}
      onCancel={onClose}
      footer={null}
      centered
      width={CONFIG_PREVIEW_MODAL_WIDTH}
    >
      {!hasAny ? (
        <Empty description={t('common.noData')} />
      ) : (
        <Tabs
          items={items}
          defaultActiveKey={items[0]?.key}
          destroyOnHidden
        />
      )}
    </Modal>
  );
};

export default GrokConfigPreviewModal;
