import { useState, type FC, type ReactNode } from 'react';
import { Empty, Modal, Typography } from 'antd';
import { useTranslation } from 'react-i18next';
import PlainTextEditor from '@/components/common/PlainTextEditor';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  CONFIG_PREVIEW_MODAL_WIDTH,
  CONFIG_PREVIEW_TABS_EDITOR_HEIGHT,
} from '@/components/common/configPreviewLayout';
import type { DshRuntimeConfig } from '@/types/dsh';

const { Text } = Typography;

export interface DshConfigPreviewModalProps {
  open: boolean;
  onClose: () => void;
  title?: string;
  data: DshRuntimeConfig | null;
}

const DshConfigPreviewModal: FC<DshConfigPreviewModalProps> = ({
  open,
  onClose,
  title,
  data,
}) => {
  const { t } = useTranslation();
  const [activeKey, setActiveKey] = useState('');

  const configValue = data?.configContent ?? null;
  const credentialsValue = data?.credentialsContent ?? null;
  const promptValue = data?.promptContent ?? null;
  const cordisPatchValue = data?.cordisPatchContent ?? null;

  // `configContent` is whatever layer is live: the profile patch since dsh
  // 0.1.7, legacy settings.yaml before that. Label it truthfully.
  const configLabel = data?.profile
    ? t('dsh.preview.profilePatchTitle', {
        defaultValue: 'Profile Patch ({{profile}})',
        profile: data.profile,
      })
    : t('dsh.preview.settingsYamlTitle', { defaultValue: 'settings.yaml' });

  const items: Array<{ key: string; label: ReactNode; children: ReactNode }> = [];

  if (configValue !== null) {
    items.push({
      key: 'config',
      label: configLabel,
      children: (
        <div style={{ padding: '4px 0' }}>
          <PlainTextEditor value={configValue} readOnly language="yaml" height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT} />
        </div>
      ),
    });
  }

  if (credentialsValue !== null) {
    items.push({
      key: 'credentials',
      label: t('dsh.preview.credentialsYamlTitle', { defaultValue: '.credentials.yaml' }),
      children: (
        <div style={{ padding: '4px 0' }}>
          <PlainTextEditor value={credentialsValue} readOnly language="yaml" height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT} />
        </div>
      ),
    });
  }

  if (promptValue !== null) {
    items.push({
      key: 'prompt',
      label: t('dsh.preview.agentsMdTitle', { defaultValue: 'AGENTS.md' }),
      children: (
        <div style={{ padding: '4px 0' }}>
          <PlainTextEditor value={promptValue} readOnly language="markdown" height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT} />
        </div>
      ),
    });
  }

  if (cordisPatchValue !== null) {
    items.push({
      key: 'cordis-patch',
      // Home-level patch: MCP rows only. Never confuse it with the profile patch
      // tab above, which is the live provider/default-model layer.
      label: t('dsh.preview.cordisPatchTitle', { defaultValue: 'cordis.patch.yml' }),
      children: (
        <div style={{ padding: '4px 0' }}>
          <PlainTextEditor value={cordisPatchValue} readOnly language="yaml" height={CONFIG_PREVIEW_TABS_EDITOR_HEIGHT} />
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

export default DshConfigPreviewModal;
