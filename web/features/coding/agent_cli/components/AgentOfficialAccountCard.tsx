import React from 'react';
import { Alert, Button, Space, Spin } from 'antd';
import { LinkOutlined, SyncOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import { CardShell } from '@/features/coding/shared/providerCardVariants';
import {
  OfficialAccountCount,
  OfficialAccountHeadingIcon,
  OfficialAccountsSection,
  type OfficialAccountPendingAction,
} from '@/features/coding/shared/officialAccounts';
import type { ProviderViewMode } from '@/features/coding/shared/providerList';
import { ProviderCompactCard } from '@/features/coding/shared/providerCardView';
import { buildAgentOfficialAccountRows } from '../utils/agentOfficialAccountRows';
import type { AgentOfficialAccount } from '@/services/pluginAgentsApi';

export interface AgentOfficialAccountCardProps {
  accounts: AgentOfficialAccount[];
  loading: boolean;
  /** Already-localized load failure; rendered as an alert, never as "not signed in". */
  error: string;
  /** Gateway takeover is active, so no account is the runtime's current one. */
  takeoverActive: boolean;
  oauthPending: boolean;
  pending: OfficialAccountPendingAction | null;
  /** Sortable id, so the card can be dragged among the provider cards. */
  sortableId: string;
  dragDisabled: boolean;
  viewMode: ProviderViewMode;
  /** Only drivers that support OAuth show the sign-in entry. */
  loginAvailable: boolean;
  onLogin: () => void;
  onSaveCurrent: () => void;
  onApply: (account: AgentOfficialAccount) => void;
  onDelete: (account: AgentOfficialAccount) => void;
  onRefresh: (account: AgentOfficialAccount) => void;
  onViewDetails: (account: AgentOfficialAccount) => void;
  onRetry: () => void;
}

/**
 * 插件版 agent 列表里的官方账号卡片。
 *
 * 账号行来自通用 `AgentOfficialAccount`，行映射走
 * `buildAgentOfficialAccountRows`，区块本身是共享的 `OfficialAccountsSection`。
 * 与 ZCode 的官方账号卡片一样，它是 provider 列表的成员而不是一个 provider：
 * 列表布局用 `CardShell` 外壳，卡片布局用 `ProviderCompactCard`，两种视图共享
 * 同一份账号块（卡片视图把它放进详情侧栏）。
 */
const AgentOfficialAccountCard: React.FC<AgentOfficialAccountCardProps> = ({
  accounts,
  loading,
  error,
  takeoverActive,
  oauthPending,
  pending,
  sortableId,
  dragDisabled,
  viewMode,
  loginAvailable,
  onLogin,
  onSaveCurrent,
  onApply,
  onDelete,
  onRefresh,
  onViewDetails,
  onRetry,
}) => {
  const { t } = useTranslation();
  // The list card folds its account rows; the card view's detail sidebar keeps
  // them open (the shared section's `withHeading=false` branch).
  const [accountsCollapsed, setAccountsCollapsed] = React.useState(false);

  const accountRows = React.useMemo(
    () => buildAgentOfficialAccountRows(accounts, t),
    [accounts, t],
  );

  /**
   * 接管期间不要把这些账号标成“默认”：登录凭据仍然真实存在，但运行时当前使用的
   * 是网关，不是某个官方账号。卡片第二行的“当前登录”仍显示真实登录，因为它描述
   * 的是凭据状态而不是运行时。
   */
  const displayRows = React.useMemo(
    () => (takeoverActive
      ? accountRows.map((row) => ({ ...row, isApplied: false }))
      : accountRows),
    [accountRows, takeoverActive],
  );

  const accountById = (id: string) => accounts.find((account) => account.id === id);

  const currentLoginRow =
    accountRows.find((row) => row.isApplied)
    ?? accountRows.find((row) => row.isVirtual);

  // 加载中且尚无数据、或加载失败且尚无数据时，不要显示“未登录”：那不是事实。
  const showCurrentLogin = accounts.length > 0 || (!loading && !error);

  const loginAction = loginAvailable ? (
    <Button
      type="text"
      size="small"
      icon={<LinkOutlined />}
      style={{ fontSize: 12 }}
      loading={oauthPending}
      disabled={oauthPending}
      onClick={onLogin}
    >
      {t('antigravity.officialAccounts.loginOauth')}
    </Button>
  ) : undefined;

  const errorAlert = error ? (
    <Alert
      type="warning"
      showIcon
      message={error}
      action={(
        <Button size="small" icon={<SyncOutlined />} onClick={onRetry}>
          {t('common.refresh')}
        </Button>
      )}
      style={{ marginBottom: accounts.length > 0 ? 8 : undefined }}
    />
  ) : null;

  const renderSection = (withHeading: boolean) => (
    <OfficialAccountsSection
      variant="standalone"
      {...(withHeading ? { headingTitle: t('agentCli.officialAccountsTitle') } : {})}
      listTitle={t('common.officialAccount.listTitle')}
      {...(withHeading
        ? {
            collapsed: accountsCollapsed,
            onToggleCollapsed: () => setAccountsCollapsed((current) => !current),
          }
        : {})}
      hint={t('agentCli.officialManagedHint')}
      applyHint={t('agentCli.officialApplyHint')}
      emptyText={t('antigravity.officialAccounts.empty')}
      accounts={displayRows}
      loginAction={loginAction}
      pending={pending}
      actionsDisabled={oauthPending}
      onSaveLocal={() => onSaveCurrent()}
      onApply={(row) => {
        const account = accountById(row.id);
        if (account) {
          onApply(account);
        }
      }}
      onDelete={(row) => {
        const account = accountById(row.id);
        if (account) {
          onDelete(account);
        }
      }}
      onRefresh={(row) => {
        const account = accountById(row.id);
        if (account) {
          onRefresh(account);
        }
      }}
      onViewDetails={(row) => {
        const account = accountById(row.id);
        if (account) {
          onViewDetails(account);
        }
      }}
    />
  );

  /**
   * 区块的唯一状态分支：无数据时加载中显示 spinner、失败显示 Alert；已有数据时
   * 保留旧行（刷新失败不应清空列表），错误提示叠在上方。
   */
  const renderAccountBlock = (withHeading: boolean) => {
    if (loading && accounts.length === 0) {
      return (
        <div style={{ padding: 24, textAlign: 'center' }}>
          <Spin />
        </div>
      );
    }
    if (error && accounts.length === 0) {
      return errorAlert;
    }
    return (
      <Spin spinning={loading}>
        {errorAlert}
        {renderSection(withHeading)}
      </Spin>
    );
  };

  if (viewMode === 'card') {
    return (
      <ProviderCompactCard
        provider={{
          id: sortableId,
          name: t('agentCli.officialAccountsTitle'),
        }}
        // 账号卡不是 provider，不能响应“定位”：应用官方账号时页面把定位目标
        // 指向 provider 注册表，而不是这张卡。
        locateAnchor={false}
        memberKind="official-account"
        namePrefix={<OfficialAccountHeadingIcon />}
        nameTags={<OfficialAccountCount count={accounts.length} />}
        subtitle={showCurrentLogin
          ? [{
              label: t('common.officialAccount.currentLogin'),
              value: currentLoginRow
                ? currentLoginRow.label
                : t('common.officialAccount.currentLoginNone'),
            }]
          : undefined}
        actionPlacement="subtitle"
        providerState={{
          draggable: !dragDisabled,
          sortableId,
        }}
        detail={{
          title: (
            <Space size={6}>
              <OfficialAccountHeadingIcon />
              {t('common.officialAccount.headingTitle')}
            </Space>
          ),
          statusTags: <OfficialAccountCount count={accounts.length} />,
          sections: [{
            key: 'officialAccounts',
            content: renderAccountBlock(false),
          }],
        }}
      />
    );
  }

  return (
    <CardShell sortableId={sortableId} draggable={!dragDisabled}>
      {renderAccountBlock(true)}
    </CardShell>
  );
};

export default AgentOfficialAccountCard;
