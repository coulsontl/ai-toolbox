import React from 'react';
import { Modal, Typography } from 'antd';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import {
  CONFIG_PREVIEW_EDITOR_HEIGHT,
  CONFIG_PREVIEW_MODAL_WIDTH,
} from '@/components/common/configPreviewLayout';

const { Text } = Typography;

export interface JsonPreviewModalProps {
  open: boolean;
  onClose: () => void;
  title?: string;
  data: unknown;
}

const JsonPreviewModal: React.FC<JsonPreviewModalProps> = ({
  open,
  onClose,
  title,
  data,
}) => {
  const { t } = useTranslation();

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
      <JsonEditor
        value={data}
        readOnly={true}
        mode="text"
        height={CONFIG_PREVIEW_EDITOR_HEIGHT}
        resizable={false}
        showMainMenuBar={false}
        showStatusBar={false}
      />
    </Modal>
  );
};

export default JsonPreviewModal;
