import React from 'react';
import { Button, Descriptions, Modal, Typography } from 'antd';
import { CopyOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import type { AgentOfficialAccount } from '@/services/pluginAgentsApi';

const { Text } = Typography;
const EMPTY_VALUE = '-';

/**
 * Reset/expiry fields arrive as strings: the generic DTO keeps epoch seconds
 * as strings so drivers can also supply RFC3339 values without changing type.
 */
function formatTimestamp(value?: string | null): string {
  if (!value) {
    return EMPTY_VALUE;
  }
  const numeric = value.trim();
  if (/^\d+$/.test(numeric)) {
    return new Date(Number(numeric) * 1000).toLocaleString();
  }
  const date = new Date(numeric);
  return Number.isNaN(date.getTime()) ? numeric : date.toLocaleString();
}

function renderTokenPreview(previewValue: string, onCopy: () => void): React.ReactNode {
  return (
    <div style={{ display: 'flex', alignItems: 'flex-start', gap: 8, maxWidth: '100%' }}>
      <div
        style={{
          flex: 1,
          minWidth: 0,
          whiteSpace: 'nowrap',
          overflow: 'hidden',
          textOverflow: 'ellipsis',
          fontFamily: 'ui-monospace, SFMono-Regular, SF Mono, Menlo, Consolas, monospace',
          fontSize: 12,
        }}
      >
        {previewValue}
      </div>
      <Button
        type="text"
        size="small"
        icon={<CopyOutlined />}
        onClick={onCopy}
        style={{ height: 'auto', paddingInline: 4, flexShrink: 0 }}
      />
    </div>
  );
}

export interface AgentOfficialAccountDetailsModalProps {
  open: boolean;
  account: AgentOfficialAccount | null;
  onClose: () => void;
  /** 复制动作走后端命令；本组件永远不读取、打印或持有 token 明文。 */
  onCopyToken: (kind: 'access' | 'refresh') => void;
}

/**
 * 插件版 agent 页的官方账号明细。
 *
 * 字段与格式与原生账号页的详情弹窗一致；账号行来自通用
 * `AgentOfficialAccount`，因此这里只负责展示后端给出的脱敏预览。
 */
const AgentOfficialAccountDetailsModal: React.FC<AgentOfficialAccountDetailsModalProps> = ({
  open,
  account,
  onClose,
  onCopyToken,
}) => {
  const { t } = useTranslation();

  return (
    <Modal
      open={open && account !== null}
      title={t('antigravity.provider.officialAccountDetailsTitle')}
      onCancel={onClose}
      footer={null}
      width={720}
    >
      {account && (
        <Descriptions column={1} size="small" bordered>
          <Descriptions.Item label={t('antigravity.provider.officialAccountLabel')}>
            {account.email
              || (account.isVirtual
                ? t('antigravity.provider.officialAccountLocal')
                : account.projectId || account.name)}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountProjectId')}>
            {account.projectId || EMPTY_VALUE}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountPlanType')}>
            {account.planType || EMPTY_VALUE}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccount5hLimit')}>
            {account.limit5hText || EMPTY_VALUE}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccount5hResetAt')}>
            {formatTimestamp(account.limit5hResetAt)}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountWeeklyLimit')}>
            {account.limitWeeklyText || EMPTY_VALUE}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountWeeklyResetAt')}>
            {formatTimestamp(account.limitWeeklyResetAt)}
          </Descriptions.Item>
          {account.lastError && (
            <Descriptions.Item label={t('antigravity.provider.officialAccountLastError')}>
              <Text type="danger" style={{ fontSize: 12 }}>
                {account.lastError}
              </Text>
            </Descriptions.Item>
          )}
          <Descriptions.Item label={t('antigravity.provider.officialAccountTokenExpiresAt')}>
            {formatTimestamp(account.tokenExpiresAt)}
          </Descriptions.Item>
          {account.accessTokenPreview?.trim() ? (
            // Only render a copy action when the driver actually published a
            // preview: file-snapshot accounts carry no token metadata, and the
            // backend copy command would reject the request.
            <Descriptions.Item label={t('antigravity.provider.officialAccountAccessToken')}>
              {renderTokenPreview(
                account.accessTokenPreview.trim(),
                () => onCopyToken('access'),
              )}
            </Descriptions.Item>
          ) : null}
          {account.refreshTokenPreview?.trim() ? (
            <Descriptions.Item label={t('antigravity.provider.officialAccountRefreshToken')}>
              {renderTokenPreview(
                account.refreshTokenPreview.trim(),
                () => onCopyToken('refresh'),
              )}
            </Descriptions.Item>
          ) : null}
        </Descriptions>
      )}
    </Modal>
  );
};

export default AgentOfficialAccountDetailsModal;
