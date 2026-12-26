import { useState, type FC, type ReactNode } from 'react';
import { Empty, Modal, Typography } from 'antd';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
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
  const [activeKey, setActiveKey] = useState('');

  const authValue = data?.auth ?? null;
  const configValue = data?.config ?? null;

  const items: Array<{ key: string; label: ReactNode; children: ReactNode }> = [];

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
  const activeItem = items.find((item) => item.key === activeKey) ?? items[0];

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
        <>
          <SegmentedTabs<string>
            role="tablist"
            ariaLabel={t('common.previewConfig')}
            value={activeItem?.key ?? ''}
            options={items.map((item) => ({ value: item.key, label: item.label }))}
            onChange={setActiveKey}
            style={{ marginBottom: 12 }}
          />
          {activeItem?.children}
        </>
      )}
    </Modal>
  );
};

export default GrokConfigPreviewModal;
