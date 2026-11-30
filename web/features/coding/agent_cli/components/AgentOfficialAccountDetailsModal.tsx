import React from 'react';
import { Button, Descriptions, Modal, Typography } from 'antd';
import { CopyOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import type { AntigravityOfficialAccount } from '@/types/antigravity';

const { Text } = Typography;
const EMPTY_VALUE = '-';

function formatUnixTimestamp(timestamp?: number | null): string {
  if (!timestamp) {
    return EMPTY_VALUE;
  }
  return new Date(timestamp * 1000).toLocaleString();
}

function formatDateTime(dateStr?: string | null): string {
  if (!dateStr) {
    return EMPTY_VALUE;
  }
  const date = new Date(dateStr);
  return Number.isNaN(date.getTime()) ? dateStr : date.toLocaleString();
}

function tokenPreview(
  tokenKind: 'access' | 'refresh',
  account: AntigravityOfficialAccount,
): string {
  const preview = tokenKind === 'access'
    ? account.accessTokenPreview
    : account.refreshTokenPreview;
  return preview?.trim() || EMPTY_VALUE;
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
  account: AntigravityOfficialAccount | null;
  onClose: () => void;
  /** 复制动作走后端命令；本组件永远不读取、打印或持有 token 明文。 */
  onCopyToken: (kind: 'access' | 'refresh') => void;
}

/**
 * 插件版 agent 页的官方账号明细。
 *
 * 字段与格式与原生 Antigravity 页的详情弹窗一致；账号行来自同一份
 * `AntigravityOfficialAccount`，因此这里只负责展示后端给出的脱敏预览。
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
            {formatUnixTimestamp(account.limit5hResetAt)}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountWeeklyLimit')}>
            {account.limitWeeklyText || EMPTY_VALUE}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountWeeklyResetAt')}>
            {formatUnixTimestamp(account.limitWeeklyResetAt)}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountLastLimitRefreshAt')}>
            {formatDateTime(account.lastLimitsFetchedAt)}
          </Descriptions.Item>
          {account.lastError && (
            <Descriptions.Item label={t('antigravity.provider.officialAccountLastError')}>
              <Text type="danger" style={{ fontSize: 12 }}>
                {account.lastError}
              </Text>
            </Descriptions.Item>
          )}
          <Descriptions.Item label={t('antigravity.provider.officialAccountTokenExpiresAt')}>
            {formatUnixTimestamp(account.tokenExpiresAt)}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountAccessToken')}>
            {renderTokenPreview(
              tokenPreview('access', account),
              () => onCopyToken('access'),
            )}
          </Descriptions.Item>
          <Descriptions.Item label={t('antigravity.provider.officialAccountRefreshToken')}>
            {renderTokenPreview(
              tokenPreview('refresh', account),
              () => onCopyToken('refresh'),
            )}
          </Descriptions.Item>
        </Descriptions>
      )}
    </Modal>
  );
};

export default AgentOfficialAccountDetailsModal;
