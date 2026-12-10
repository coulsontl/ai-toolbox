import React from 'react';
import { App } from 'antd';
import { useTranslation } from 'react-i18next';
import {
  applyAgentOfficialAccount,
  cancelAgentOfficialAccountLogin,
  copyAgentOfficialAccountToken,
  deleteAgentOfficialAccount,
  detectAgentOfficialAccountLoginClipboard,
  getAgentOfficialAccountsStatus,
  listAgentOfficialAccounts,
  pollAgentOfficialAccountLogin,
  refreshAgentOfficialAccount,
  reopenAgentOfficialAccountLogin,
  saveAgentOfficialLocalAccount,
  startAgentOfficialAccountLogin,
  submitAgentOfficialAccountLogin,
  updateAgentOfficialAccountMeta,
  type AgentCliInfo,
  type AgentOfficialAccount,
  type AgentOfficialAccountsStatus,
  type AgentOfficialApplyResult,
  type AgentOfficialLoginStart,
} from '@/services/pluginAgentsApi';
import type { OfficialAccountPendingAction } from '@/features/coding/shared/officialAccounts';

export interface UseAgentOfficialAccountsOptions {
  agentId: string;
  agent: AgentCliInfo | null;
  /**
   * Hands the post-switch outcome to the Antigravity process hook, which owns
   * the toast / stale-process notification. Omitted by hosts that only need
   * the plain success toast.
   */
  onAntigravitySwitchOutcome?: (result: AgentOfficialApplyResult) => void;
}

/** The start DTO plus the local deadline the countdown is derived from. */
interface OfficialLoginSessionState {
  start: AgentOfficialLoginStart;
  expiresAtMs: number;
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
  onAntigravitySwitchOutcome,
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

  // ---- official login flow ------------------------------------------------
  const [officialLoginSession, setOfficialLoginSession] =
    React.useState<OfficialLoginSessionState | null>(null);
  const [officialLoginOpen, setOfficialLoginOpen] = React.useState(false);
  const [officialLoginRemainingSeconds, setOfficialLoginRemainingSeconds] = React.useState(0);
  const [officialLoginSubmitting, setOfficialLoginSubmitting] = React.useState(false);
  const [officialLoginError, setOfficialLoginError] = React.useState<string | null>(null);
  const [officialLoginStopped, setOfficialLoginStopped] = React.useState(false);
  const [officialMetaSaving, setOfficialMetaSaving] = React.useState(false);
  /** The live flow, readable from callbacks without stale state closures. */
  const loginSessionRef = React.useRef<OfficialLoginSessionState | null>(null);
  const loginPollInFlightRef = React.useRef(false);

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

  /** Clear the active flow locally; the backend flow is left untouched. */
  const clearOfficialLoginSession = React.useCallback(() => {
    loginSessionRef.current = null;
    setOfficialLoginSession(null);
    setOfficialLoginOpen(false);
    setOfficialLoginError(null);
    setOfficialLoginStopped(false);
    setOfficialLoginRemainingSeconds(0);
    setOfficialLoginSubmitting(false);
  }, []);

  const finishOfficialLogin = React.useCallback(async () => {
    clearOfficialLoginSession();
    message.success(t('agentCli.officialAccounts.loginSuccess'));
    await loadManagedOfficialAccounts(agent);
  }, [agent, clearOfficialLoginSession, loadManagedOfficialAccounts, message, t]);

  /**
   * ACP flows complete through the callback; terminal/desktop flows complete
   * when the external client writes the credential. Polling is the single
   * completion path for all three.
   */
  const pollOfficialLogin = React.useCallback(async (flowId: string) => {
    if (loginPollInFlightRef.current) {
      return;
    }
    if (loginSessionRef.current?.start.flowId !== flowId) {
      return;
    }
    loginPollInFlightRef.current = true;
    try {
      const account = await pollAgentOfficialAccountLogin(agentId, flowId);
      if (!mountedRef.current || loginSessionRef.current?.start.flowId !== flowId) {
        return;
      }
      if (account) {
        await finishOfficialLogin();
      }
    } catch (error) {
      if (!mountedRef.current || loginSessionRef.current?.start.flowId !== flowId) {
        return;
      }
      // Backend poll errors mean the flow has ended/timed out/been interrupted;
      // stop polling so we do not hammer a dead flowId every second.
      setOfficialLoginStopped(true);
      setOfficialLoginError(
        (error instanceof Error ? error.message : String(error)) || t('common.error'),
      );
    } finally {
      loginPollInFlightRef.current = false;
    }
  }, [agentId, finishOfficialLogin, t]);

  // Poll the backend flow while the dialog is open. ACP completes as soon as
  // the browser callback is submitted, so it gets the tighter interval.
  React.useEffect(() => {
    if (!officialLoginOpen || !officialLoginSession || officialLoginStopped) {
      return;
    }
    const flowId = officialLoginSession.start.flowId;
    if (
      officialLoginSession.start.surface === 'desktop'
      && officialLoginSession.start.alreadySignedIn
    ) {
      // The user may already have signed in before opening the flow; still
      // collect it immediately instead of making them wait the first interval.
      void pollOfficialLogin(flowId);
    }
    const intervalMs = officialLoginSession.start.surface === 'acp' ? 1000 : 2000;
    const timer = window.setInterval(() => {
      void pollOfficialLogin(flowId);
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [officialLoginOpen, officialLoginSession, officialLoginStopped, pollOfficialLogin]);

  React.useEffect(() => {
    if (!officialLoginOpen || !officialLoginSession) {
      setOfficialLoginRemainingSeconds(0);
      return;
    }
    const updateRemainingSeconds = () => {
      setOfficialLoginRemainingSeconds(
        Math.max(0, Math.ceil((officialLoginSession.expiresAtMs - Date.now()) / 1000)),
      );
    };
    updateRemainingSeconds();
    const timer = window.setInterval(updateRemainingSeconds, 1000);
    return () => window.clearInterval(timer);
  }, [officialLoginOpen, officialLoginSession]);

  // The Body remounts on agent switches; an abandoned flow must not keep
  // running against the previous agent.
  React.useEffect(() => () => {
    const active = loginSessionRef.current;
    loginSessionRef.current = null;
    if (active) {
      void cancelAgentOfficialAccountLogin(agentId, active.start.flowId).catch(() => undefined);
    }
  }, [agentId]);

  const handleOfficialLogin = async () => {
    if (loginSessionRef.current) {
      setOfficialLoginOpen(true);
      return;
    }
    setOfficialOauthPending(true);
    setOfficialLoginError(null);
    setOfficialLoginStopped(false);
    try {
      const started = await startAgentOfficialAccountLogin(agentId);
      if (!mountedRef.current) {
        void cancelAgentOfficialAccountLogin(agentId, started.flowId).catch(() => undefined);
        return;
      }
      const nextSession: OfficialLoginSessionState = {
        start: started,
        expiresAtMs: Date.now() + Math.max(0, started.expiresIn) * 1000,
      };
      loginSessionRef.current = nextSession;
      setOfficialLoginSession(nextSession);
      // Seed the countdown so the first paint shows the wait state, not
      // "expired" while the first effect tick is still pending.
      setOfficialLoginRemainingSeconds(Math.max(0, started.expiresIn));
      setOfficialLoginOpen(true);
    } catch (error) {
      if (mountedRef.current) {
        message.error(t('agentCli.officialAccounts.loginStartFailed', {
          error: error instanceof Error ? error.message : String(error),
        }));
      }
    } finally {
      if (mountedRef.current) {
        setOfficialOauthPending(false);
      }
    }
  };

  const handleOfficialLoginCancel = React.useCallback(() => {
    const active = loginSessionRef.current;
    clearOfficialLoginSession();
    if (active) {
      // Closing the dialog restores the previous sign-in in terminal/desktop
      // flows; in ACP it simply abandons the pending callback.
      void cancelAgentOfficialAccountLogin(agentId, active.start.flowId).catch(() => undefined);
    }
  }, [agentId, clearOfficialLoginSession]);

  const handleOfficialLoginSubmit = async (value: string) => {
    const active = loginSessionRef.current;
    if (!active) {
      return;
    }
    setOfficialLoginSubmitting(true);
    setOfficialLoginError(null);
    try {
      await submitAgentOfficialAccountLogin(agentId, active.start.flowId, value);
      if (
        !mountedRef.current
        || loginSessionRef.current?.start.flowId !== active.start.flowId
      ) {
        return;
      }
      // The submit may complete the flow synchronously; check once right away
      // instead of waiting for the next interval tick.
      await pollOfficialLogin(active.start.flowId);
    } catch (error) {
      if (
        mountedRef.current
        && loginSessionRef.current?.start.flowId === active.start.flowId
      ) {
        setOfficialLoginError(
          (error instanceof Error ? error.message : String(error)) || t('common.error'),
        );
      }
    } finally {
      if (mountedRef.current) {
        setOfficialLoginSubmitting(false);
      }
    }
  };

  const handleOfficialLoginReopen = async () => {
    const active = loginSessionRef.current;
    if (!active) {
      return;
    }
    try {
      await reopenAgentOfficialAccountLogin(agentId, active.start.flowId);
    } catch (error) {
      if (
        mountedRef.current
        && loginSessionRef.current?.start.flowId === active.start.flowId
      ) {
        setOfficialLoginError(
          (error instanceof Error ? error.message : String(error)) || t('common.error'),
        );
      }
    }
  };

  const handleOfficialLoginDetectClipboard = async (): Promise<string | null> => {
    const active = loginSessionRef.current;
    if (!active) {
      return null;
    }
    try {
      return await detectAgentOfficialAccountLoginClipboard(agentId, active.start.flowId);
    } catch {
      // Detection is an optional convenience; the manual input stays usable.
      return null;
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
      message.success(t('agentCli.officialAccounts.saveLocalSuccess'));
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
      const result = await applyAgentOfficialAccount(agentId, account.id);
      if (!mountedRef.current) {
        return;
      }
      // The Antigravity page supplies a process-aware reporter; other hosts
      // (and non-process drivers) keep the plain success toast.
      if (onAntigravitySwitchOutcome) {
        onAntigravitySwitchOutcome(result);
      } else {
        message.success(t('common.success'));
      }
      await loadManagedOfficialAccounts(agent);
      // A quota refresh is a best-effort follow-up: the switch already
      // succeeded, so a slow or failed refresh must not turn it into an error.
      void refreshAgentOfficialAccount(agentId, account.id, false)
        .then((refreshed) => {
          if (!mountedRef.current) {
            return;
          }
          setOfficialAccounts((previous) => previous.map((item) => (
            item.id === refreshed.id ? refreshed : item
          )));
          setOfficialDetails((current) => (
            current && current.id === refreshed.id ? refreshed : current
          ));
        })
        .catch(() => undefined);
    } catch (error) {
      if (mountedRef.current) {
        message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
      }
    } finally {
      if (mountedRef.current) {
        setOfficialPending(null);
      }
    }
  };

  const handleOfficialUpdateMeta = async (
    account: AgentOfficialAccount,
    note: string,
    planType: string | null,
  ) => {
    setOfficialMetaSaving(true);
    try {
      const updated = await updateAgentOfficialAccountMeta(
        agentId,
        account.id,
        note.trim() || null,
        planType?.trim() || null,
      );
      if (!mountedRef.current) {
        return;
      }
      message.success(t('agentCli.officialAccounts.metaSaved'));
      setOfficialDetails((current) => (
        current && current.id === updated.id ? updated : current
      ));
      await loadManagedOfficialAccounts(agent);
    } catch (error) {
      if (mountedRef.current) {
        message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
      }
    } finally {
      if (mountedRef.current) {
        setOfficialMetaSaving(false);
      }
    }
  };

  const handleOfficialDelete = (account: AgentOfficialAccount) => {
    // The applied account is the live login; deleting it would leave the
    // client signed out with no way back through this list.
    if (account.isApplied) {
      message.warning(t('agentCli.officialAccounts.appliedCannotDelete'));
      return;
    }
    modal.confirm({
      title: t('agentCli.officialAccounts.deleteConfirm', {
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
      message.success(t('agentCli.officialAccounts.refreshSuccess'));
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
    officialMetaSaving,
    loadManagedOfficialAccounts,
    handleOfficialLogin,
    handleOfficialLoginCancel,
    handleOfficialLoginSubmit,
    handleOfficialLoginReopen,
    handleOfficialLoginDetectClipboard,
    officialLoginOpen,
    officialLoginSession: officialLoginSession?.start ?? null,
    officialLoginRemainingSeconds,
    officialLoginSubmitting,
    officialLoginError,
    handleOfficialSaveCurrent,
    handleOfficialApply,
    handleOfficialUpdateMeta,
    handleOfficialDelete,
    handleOfficialRefresh,
    handleOfficialViewDetails,
    handleOfficialCopyToken,
  };
}
