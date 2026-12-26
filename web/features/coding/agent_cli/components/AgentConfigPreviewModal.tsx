import type { FC } from 'react';
import { Empty, Modal, Spin, Tabs, Typography } from 'antd';
import type { TabsProps } from 'antd';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import PlainTextEditor from '@/components/common/PlainTextEditor';
import TomlEditor from '@/components/common/TomlEditor';
import {
  CONFIG_PREVIEW_MODAL_WIDTH,
  CONFIG_PREVIEW_TABS_EDITOR_HEIGHT,
} from '@/components/common/configPreviewLayout';
import type { AgentConfigPreview } from '@/services/pluginAgentsApi';

const { Text } = Typography;

export interface AgentConfigPreviewModalProps {
  open: boolean;
  onClose: () => void;
  files: AgentConfigPreview[];
  loading?: boolean;
}

function baseName(path: string): string {
  const segments = path.split(/[\\/]/).filter(Boolean);
  return segments[segments.length - 1] ?? path;
}

/**
 * Short tab labels, disambiguated with the parent folder when two manifest
 * files share a basename.
 */
function tabLabel(file: AgentConfigPreview, files: AgentConfigPreview[]): string {
  const name = baseName(file.path);
  const duplicated = files.some(
    (other) => other.fileId !== file.fileId && baseName(other.path) === name,
  );
  if (!duplicated) {
    return name;
  }
  return file.path.split(/[\\/]/).filter(Boolean).slice(-2).join('/');
}

/**
 * Read-only preview of the files this agent would write, styled after the
 * Codex preview: short tab labels and a Monaco editor per format instead of a
 * raw `<pre>`.
 */
const AgentConfigPreviewModal: FC<AgentConfigPreviewModalProps> = ({
  open,
  onClose,
  files,
  loading = false,
}) => {
  const { t } = useTranslation();

  const renderFile = (file: AgentConfigPreview) => {
    if (!file.exists) {
      return (
        <Empty
          description={t('agentCli.fileMissing')}
          style={{ marginTop: 48 }}
        />
      );
    }

    const format = file.format.toLowerCase();
    if (format === 'toml') {
      return (
        <TomlEditor
          value={file.content}
          readOnly
          height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT}
          resizable={false}
        />
      );
    }
    if (format === 'yaml') {
      return (
        <PlainTextEditor
          value={file.content}
          readOnly
          language="yaml"
          height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT}
        />
      );
    }
    if (format === 'env') {
      return (
        <PlainTextEditor
          value={file.content}
          readOnly
          height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT}
        />
      );
    }
    return (
      <JsonEditor
        value={file.content}
        readOnly
        mode="text"
        height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT}
        resizable={false}
        showMainMenuBar={false}
        showStatusBar={false}
      />
    );
  };

  const items: TabsProps['items'] = files.map((file) => ({
    key: file.fileId,
    label: <span title={file.path}>{tabLabel(file, files)}</span>,
    children: <div style={{ padding: '4px 0' }}>{renderFile(file)}</div>,
  }));

  return (
    <Modal
      title={
        <span>
          {t('agentCli.previewTitle')}{' '}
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
      destroyOnHidden
    >
      {loading ? (
        <div style={{ padding: 48, textAlign: 'center' }}>
          <Spin />
        </div>
      ) : items.length === 0 ? (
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

export default AgentConfigPreviewModal;
