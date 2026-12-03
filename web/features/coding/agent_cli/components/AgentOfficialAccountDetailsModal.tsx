import React from 'react';
import { Button, Descriptions, Modal, Typography } from 'antd';
import { CopyOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import type { AgentOfficialAccount } from '@/services/pluginAgentsApi';
import {
  getAgentOfficialAccountDetailFields,
  type AgentOfficialAccountDetailFieldKey,
} from '../utils/agentOfficialAccountDetails';

const { Text } = Typography;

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
 * 账号行来自通用 `AgentOfficialAccount`，因此这里只负责展示后端给出的脱敏预览。
 * 驱动没有发布的元数据（套餐、配额、Token 过期时间）不渲染空占位行：文件快照
 * 驱动的第三方 CLI 只有账号标识，而 Antigravity 账号会完整展示所有有效字段。
 */
const AgentOfficialAccountDetailsModal: React.FC<AgentOfficialAccountDetailsModalProps> = ({
  open,
  account,
  onClose,
  onCopyToken,
}) => {
  const { t } = useTranslation();

  const detailFieldLabels: Record<AgentOfficialAccountDetailFieldKey, string> = {
    projectId: t('agentCli.officialAccounts.projectId'),
    planType: t('agentCli.officialAccounts.planType'),
    limit5h: t('agentCli.officialAccounts.limit5h'),
    limit5hResetAt: t('agentCli.officialAccounts.limit5hResetAt'),
    limitWeekly: t('agentCli.officialAccounts.limitWeekly'),
    limitWeeklyResetAt: t('agentCli.officialAccounts.limitWeeklyResetAt'),
    tokenExpiresAt: t('agentCli.officialAccounts.tokenExpiresAt'),
  };
  const detailFields = account ? getAgentOfficialAccountDetailFields(account) : [];

  return (
    <Modal
      open={open && account !== null}
      title={t('agentCli.officialAccounts.detailsTitle')}
      onCancel={onClose}
      footer={null}
      width={720}
    >
      {account && (
        <Descriptions column={1} size="small" bordered>
          <Descriptions.Item label={t('agentCli.officialAccounts.accountLabel')}>
            {account.email
              || (account.isVirtual
                ? t('agentCli.officialAccounts.local')
                : account.projectId || account.name)}
          </Descriptions.Item>
          {detailFields.map((field) => (
            <Descriptions.Item key={field.key} label={detailFieldLabels[field.key]}>
              {field.value}
            </Descriptions.Item>
          ))}
          {account.lastError && (
            <Descriptions.Item label={t('agentCli.officialAccounts.lastError')}>
              <Text type="danger" style={{ fontSize: 12 }}>
                {account.lastError}
              </Text>
            </Descriptions.Item>
          )}
          {account.accessTokenPreview?.trim() ? (
            // Only render a copy action when the driver actually published a
            // preview: file-snapshot accounts carry no token metadata, and the
            // backend copy command would reject the request.
            <Descriptions.Item label={t('agentCli.officialAccounts.accessToken')}>
              {renderTokenPreview(
                account.accessTokenPreview.trim(),
                () => onCopyToken('access'),
              )}
            </Descriptions.Item>
          ) : null}
          {account.refreshTokenPreview?.trim() ? (
            <Descriptions.Item label={t('agentCli.officialAccounts.refreshToken')}>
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
