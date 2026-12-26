import React from 'react';
import { Alert, Button, Space, Spin } from '@/ui';
import { SyncOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import { CardShell } from '@/features/coding/shared/providerCardVariants';
import {
  OfficialAccountCount,
  OfficialAccountHeadingIcon,
  OfficialAccountsSection,
  type OfficialAccountRowView,
} from '@/features/coding/shared/officialAccounts';
import type { ProviderViewMode } from '@/features/coding/shared/providerList';
import { ProviderCompactCard } from '@/features/coding/shared/providerCardView';
import type { AgentOfficialAccountsStatus } from '@/services/pluginAgentsApi';

/** Stable sortable id; the card never joins the provider ordering. */
export const DETECT_OFFICIAL_ACCOUNT_CARD_ID = 'agent-detect-official-account';

export interface AgentDetectOfficialAccountCardProps {
  status: AgentOfficialAccountsStatus | null;
  /** Already-localized load failure; rendered inside the card. */
  error: string;
  busy: boolean;
  collapsed: boolean;
  onToggleCollapsed: () => void;
  onRefresh: () => void;
  viewMode: ProviderViewMode;
}

/**
 * Read-only official-account card for `officialAccounts.mode === 'detect'`.
 *
 * `detect` is existence-only, so the page knows a login exists but not which
 * account it is. One aggregate row is shown instead of exposing raw credential
 * paths; the shared section owns the row layout, the empty state and the
 * refresh entry. It is a list member, not a provider: no sortable id in the
 * ordering, no batch selection, no locate target.
 */
const AgentDetectOfficialAccountCard: React.FC<AgentDetectOfficialAccountCardProps> = ({
  status,
  error,
  busy,
  collapsed,
  onToggleCollapsed,
  onRefresh,
  viewMode,
}) => {
  const { t } = useTranslation();

  const rows: OfficialAccountRowView[] = status?.signedIn
    ? [
        {
          id: 'current',
          label: t('agentCli.officialAccountCurrent'),
          kindTag: t('agentCli.officialSignedIn'),
          metaLines: [t('agentCli.officialAccountManagedByClient')],
          isApplied: true,
          isVirtual: false,
        },
      ]
    : [];

  const errorAlert = error ? (
    <Alert
      type="warning"
      showIcon
      message={error}
      action={(
        <Button size="small" icon={<SyncOutlined />} loading={busy} onClick={onRefresh}>
          {t('common.refresh')}
        </Button>
      )}
    />
  ) : null;

  const renderSection = (withHeading: boolean) => (
    <OfficialAccountsSection
      variant="standalone"
      {...(withHeading ? { headingTitle: t('agentCli.officialAccountsTitle') } : {})}
      listTitle={t('common.officialAccount.listTitle')}
      hint={
        status?.conflictWithGateway
          ? t('agentCli.officialConflictHint')
          : t('agentCli.officialGenericHint')
      }
      emptyText={t('agentCli.officialSignedOut')}
      accounts={rows}
      {...(withHeading
        ? { collapsed, onToggleCollapsed }
        : {})}
      loginAction={(
        <Button
          type="text"
          size="small"
          icon={<SyncOutlined />}
          style={{ fontSize: 12 }}
          loading={busy}
          onClick={onRefresh}
        >
          {t('common.refresh')}
        </Button>
      )}
    />
  );

  const renderAccountBlock = (withHeading: boolean) => {
    if (error) {
      return errorAlert;
    }
    if (!status) {
      return (
        <div style={{ padding: 24, textAlign: 'center' }}>
          <Spin />
        </div>
      );
    }
    return renderSection(withHeading);
  };

  if (viewMode === 'card') {
    return (
      <ProviderCompactCard
        provider={{
          id: DETECT_OFFICIAL_ACCOUNT_CARD_ID,
          name: t('agentCli.officialAccountsTitle'),
        }}
        locateAnchor={false}
        memberKind="detect-official-account"
        providerState={{
          draggable: false,
          sortableId: DETECT_OFFICIAL_ACCOUNT_CARD_ID,
        }}
        namePrefix={<OfficialAccountHeadingIcon />}
        nameTags={<OfficialAccountCount count={rows.length} />}
        // Even without an action row, use the `subtitle` action band so the card
        // stays the same height as sibling provider cards in its grid row.
        actionPlacement="subtitle"
        detail={{
          title: (
            <Space size={6}>
              <OfficialAccountHeadingIcon />
              {t('common.officialAccount.headingTitle')}
            </Space>
          ),
          statusTags: <OfficialAccountCount count={rows.length} />,
          sections: [{
            key: 'officialAccounts',
            content: renderAccountBlock(false),
          }],
        }}
      />
    );
  }

  return (
    <CardShell>
      {renderAccountBlock(true)}
    </CardShell>
  );
};

export default AgentDetectOfficialAccountCard;
