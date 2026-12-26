import { useState, type FC, type ReactNode } from 'react';
import { Empty, Modal, Typography } from 'antd';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import PlainTextEditor from '@/components/common/PlainTextEditor';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  CONFIG_PREVIEW_MODAL_WIDTH,
  CONFIG_PREVIEW_TABS_EDITOR_HEIGHT,
} from '@/components/common/configPreviewLayout';

const { Text } = Typography;

export interface PreviewFile {
  key: string;
  label: string;
  /** JSON-compatible object/array or raw string content. */
  content: unknown;
  /** Monaco language id used when `content` is a string (e.g. `yaml`, `markdown`). */
  language?: string;
}

export interface FileConfigPreviewModalProps {
  open: boolean;
  onClose: () => void;
  title?: string;
  files: PreviewFile[];
}

const FileConfigPreviewModal: FC<FileConfigPreviewModalProps> = ({
  open,
  onClose,
  title,
  files,
}) => {
  const { t } = useTranslation();
  const [activeKey, setActiveKey] = useState('');

  const items: Array<{ key: string; label: ReactNode; children: ReactNode }> = [];

  for (const file of files) {
    if (file.content === undefined || file.content === null) {
      continue;
    }

    items.push({
      key: file.key,
      label: file.label,
      children: (
        <div style={{ padding: '4px 0' }}>
          {typeof file.content === 'string' ? (
            <PlainTextEditor
              value={file.content}
              readOnly
              language={file.language || 'plaintext'}
              height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT}
            />
          ) : (
            <JsonEditor
              value={file.content}
              readOnly
              mode="text"
              height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT}
              resizable={false}
              showMainMenuBar={false}
              showStatusBar={false}
            />
          )}
        </div>
      ),
    });
  }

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
      {items.length === 0 ? (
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

export default FileConfigPreviewModal;