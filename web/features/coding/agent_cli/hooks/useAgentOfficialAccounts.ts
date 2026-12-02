import React from 'react';
import { App } from 'antd';
import { useTranslation } from 'react-i18next';
import {
  applyAgentOfficialAccount,
  copyAgentOfficialAccountToken,
  deleteAgentOfficialAccount,
  getAgentOfficialAccountsStatus,
  listAgentOfficialAccounts,
  loginAgentOfficialAccount,
  refreshAgentOfficialAccount,
  saveAgentOfficialLocalAccount,
  type AgentCliInfo,
  type AgentOfficialAccount,
  type AgentOfficialAccountsStatus,
} from '@/services/pluginAgentsApi';
import type { OfficialAccountPendingAction } from '@/features/coding/shared/officialAccounts';

export interface UseAgentOfficialAccountsOptions {
  agentId: string;
  agent: AgentCliInfo | null;
}

/**
 * Owns both official-account modes:
 *
 * - `detect`: existence-only status for the read-only card.
 * - `managed`: the generic managed-account commands. The manifest's storage
 *   declaration decides how the backend moves credentials (file snapshots or
 *   the native bridge); the page never knows which CLI it is talking about.
 */
export function useAgentOfficialAccounts({
  agentId,
  agent,
}: UseAgentOfficialAccountsOptions) {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();

  /** The Body remounts per agent; a late response must not write to a new page. */
  const mountedRef = React.useRef(false);
  React.useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  /** Newest detect-status request; older responses are discarded. */
  const detectSeqRef = React.useRef(0);
  /** Newest managed-account request; older responses are discarded. */
  const managedSeqRef = React.useRef(0);

  // ---- detect mode ---------------------------------------------------------
  const [officialStatus, setOfficialStatus] = React.useState<AgentOfficialAccountsStatus | null>(null);
  const [officialError, setOfficialError] = React.useState('');
  const [officialBusy, setOfficialBusy] = React.useState(false);
  const [officialCollapsed, setOfficialCollapsed] = React.useState(false);

  /**
   * Detect-mode status is part of the page's parallel reload. A failure stays
   * inside the card, never the page-level `loadError`.
   */
  const loadDetectStatus = React.useCallback(async (target: AgentCliInfo | null) => {
    const requestSeq = detectSeqRef.current + 1;
    detectSeqRef.current = requestSeq;
    const isCurrent = () => mountedRef.current && detectSeqRef.current === requestSeq;
    if (target?.capabilities?.officialAccounts?.mode !== 'detect') {
      // Bump the generation even here: an in-flight check for a previous agent
      // must not land on this one's card.
      if (isCurrent()) {
        setOfficialStatus(null);
        setOfficialError('');
      }
      return;
    }
    try {
      const nextStatus = await getAgentOfficialAccountsStatus(agentId);
      if (!isCurrent()) {
        return;
      }
      setOfficialStatus(nextStatus);
      setOfficialError('');
    } catch (error) {
      if (!isCurrent()) {
        return;
      }
      setOfficialStatus(null);
      setOfficialError(t('agentCli.officialCheckFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    }
  }, [agentId, t]);

  const handleRefreshOfficialAccounts = React.useCallback(async () => {
    const requestSeq = detectSeqRef.current + 1;
    detectSeqRef.current = requestSeq;
    const isCurrent = () => mountedRef.current && detectSeqRef.current === requestSeq;
    setOfficialBusy(true);
    try {
      const nextStatus = await getAgentOfficialAccountsStatus(agentId);
      if (!isCurrent()) {
        return;
      }
      setOfficialStatus(nextStatus);
      setOfficialError('');
    } catch (error) {
      if (!isCurrent()) {
        return;
      }
      message.error(t('agentCli.officialCheckFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      // The spinner belongs to the user's click, not to the generation: a
      // silent reload superseding this request must not leave it spinning.
      if (mountedRef.current) {
        setOfficialBusy(false);
      }
    }
  }, [agentId, message, t]);

  // ---- managed mode --------------------------------------------------------
  const managedEnabled = agent?.capabilities?.officialAccounts?.mode === 'managed';
  const [officialAccounts, setOfficialAccounts] = React.useState<AgentOfficialAccount[]>([]);
  const [officialAccountsError, setOfficialAccountsError] = React.useState('');
  const [officialAccountsLoading, setOfficialAccountsLoading] = React.useState(false);
  const [officialPending, setOfficialPending] = React.useState<OfficialAccountPendingAction | null>(null);
  const [officialOauthPending, setOfficialOauthPending] = React.useState(false);
  const [officialDetails, setOfficialDetails] = React.useState<AgentOfficialAccount | null>(null);

  /**
   * A failure stays inside the account card: the provider list is still usable.
   * Another agent's account list must not leak into this one, so a non-managed
   * target clears the rows.
   */
  const loadManagedOfficialAccounts = React.useCallback(async (
    target: AgentCliInfo | null,
  ) => {
    const requestSeq = managedSeqRef.current + 1;
    managedSeqRef.current = requestSeq;
    const isCurrent = () => mountedRef.current && managedSeqRef.current === requestSeq;
    if (target?.capabilities?.officialAccounts?.mode !== 'managed') {
      // Bump the generation even here: rows from a previous agent's request
      // must never be written into this page.
      if (isCurrent()) {
        setOfficialAccounts([]);
        setOfficialAccountsError('');
        setOfficialAccountsLoading(false);
      }
      return;
    }
    setOfficialAccountsLoading(true);
    try {
      const nextAccounts = await listAgentOfficialAccounts(agentId);
      if (!isCurrent()) {
        return;
      }
      setOfficialAccounts(nextAccounts);
      setOfficialAccountsError('');
    } catch (error) {
      if (!isCurrent()) {
        return;
      }
      setOfficialAccountsError(t('agentCli.officialLoadFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      if (isCurrent()) {
        setOfficialAccountsLoading(false);
      }
    }
  }, [agentId, t]);

  /**
   * Per-row `canLogin` drives the save/refresh entries. An empty list cannot
   * expose a capability, so the native bridge (the only OAuth-capable driver)
   * still offers its login entry while signed out.
   */
  const managedLoginAvailable = managedEnabled
    && (officialAccounts.some((account) => account.canLogin)
      || (officialAccounts.length === 0
        && Boolean(agent?.capabilities?.officialAccounts?.tool)));

  const handleOfficialLogin = async () => {
    setOfficialOauthPending(true);
    message.loading({
      content: t('agentCli.officialLoginPending'),
      key: 'agent-official-oauth',
      duration: 0,
    });
    try {
      await loginAgentOfficialAccount(agentId);
      await loadManagedOfficialAccounts(agent);
      message.success({
        content: t('agentCli.officialLoginSuccess'),
        key: 'agent-official-oauth',
      });
    } catch (error) {
      message.error({
        content: (error instanceof Error ? error.message : String(error)) || t('common.error'),
        key: 'agent-official-oauth',
      });
    } finally {
      setOfficialOauthPending(false);
    }
  };

  const handleOfficialSaveCurrent = async () => {
    const virtualAccount = officialAccounts.find((account) => account.isVirtual);
    if (!virtualAccount) {
      return;
    }
    setOfficialPending({ accountId: virtualAccount.id, action: 'save' });
    try {
      await saveAgentOfficialLocalAccount(agentId);
      message.success(t('antigravity.officialAccounts.saveLocalSuccess'));
      await loadManagedOfficialAccounts(agent);
    } catch (error) {
      message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
    } finally {
      setOfficialPending(null);
    }
  };

  const handleOfficialApply = async (account: AgentOfficialAccount) => {
    setOfficialPending({ accountId: account.id, action: 'apply' });
    try {
      await applyAgentOfficialAccount(agentId, account.id);
      message.success(t('common.success'));
      await loadManagedOfficialAccounts(agent);
    } catch (error) {
      message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
    } finally {
      setOfficialPending(null);
    }
  };

  const handleOfficialDelete = (account: AgentOfficialAccount) => {
    // The applied account is the live login; deleting it would leave the
    // client signed out with no way back through this list.
    if (account.isApplied) {
      message.warning(t('antigravity.provider.appliedCannotDelete'));
      return;
    }
    modal.confirm({
      title: t('antigravity.provider.officialAccountDeleteConfirm', {
        name: account.email || account.projectId || account.name,
      }),
      okText: t('common.delete'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        setOfficialPending({ accountId: account.id, action: 'delete' });
        try {
          await deleteAgentOfficialAccount(agentId, account.id);
          message.success(t('common.success'));
          await loadManagedOfficialAccounts(agent);
        } catch (error) {
          message.error(
            (error instanceof Error ? error.message : String(error)) || t('common.error'),
          );
        } finally {
          setOfficialPending(null);
        }
      },
    });
  };

  const handleOfficialRefresh = async (account: AgentOfficialAccount) => {
    const requestSeq = managedSeqRef.current + 1;
    managedSeqRef.current = requestSeq;
    const isCurrent = () => mountedRef.current && managedSeqRef.current === requestSeq;
    setOfficialPending({ accountId: account.id, action: 'refresh' });
    try {
      const refreshed = await refreshAgentOfficialAccount(agentId, account.id);
      if (account.isVirtual) {
        // The virtual row is not stored, so a reload could not return it;
        // replace it in place — but only if no newer list request won the race.
        if (!isCurrent()) {
          return;
        }
        setOfficialAccounts((previous) => previous.map((item) => (
          item.id === account.id ? refreshed : item
        )));
      } else {
        // Start a fresh read after the token was refreshed. It is itself
        // generation-guarded, so even a superseded refresh ends on the newest
        // rows instead of leaving the list as it was before the refresh.
        await loadManagedOfficialAccounts(agent);
        if (!mountedRef.current) {
          return;
        }
      }
      message.success(t('antigravity.officialAccounts.refreshSuccess'));
    } catch (error) {
      if (!isCurrent()) {
        return;
      }
      message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
    } finally {
      if (mountedRef.current) {
        setOfficialPending(null);
      }
    }
  };

  const handleOfficialViewDetails = (account: AgentOfficialAccount) => {
    setOfficialDetails(account);
  };

  const handleOfficialCopyToken = async (
    account: AgentOfficialAccount,
    tokenKind: 'access' | 'refresh',
  ) => {
    try {
      // The backend copies straight into the clipboard; the token value never
      // enters this page's state, logs, or error text.
      await copyAgentOfficialAccountToken(agentId, account.id, tokenKind);
      message.success(t('common.copied'));
    } catch (error) {
      message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
    }
  };

  return {
    // detect
    officialStatus,
    officialError,
    officialBusy,
    officialCollapsed,
    setOfficialCollapsed,
    loadDetectStatus,
    handleRefreshOfficialAccounts,
    // managed
    managedEnabled,
    managedLoginAvailable,
    officialAccounts,
    officialAccountsError,
    officialAccountsLoading,
    officialPending,
    officialOauthPending,
    officialDetails,
    setOfficialDetails,
    loadManagedOfficialAccounts,
    handleOfficialLogin,
    handleOfficialSaveCurrent,
    handleOfficialApply,
    handleOfficialDelete,
    handleOfficialRefresh,
    handleOfficialViewDetails,
    handleOfficialCopyToken,
  };
}
