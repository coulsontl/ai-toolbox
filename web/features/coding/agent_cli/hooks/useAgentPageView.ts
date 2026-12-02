import React from 'react';
import { useTranslation } from 'react-i18next';
import type {
  AgentCliInfo,
  AgentDiagnosticNotice,
  AgentTakeoverStatus,
} from '@/services/pluginAgentsApi';
import {
  isSessionTool,
  type SessionToolRef,
} from '@/features/coding/shared/sessionManager';
import {
  buildHintLines,
  groupAgentDiagnostics,
  localizedNoticeText,
} from '../utils/agentDiagnostics';

export interface UseAgentPageViewOptions {
  agent: AgentCliInfo | null;
  status: AgentTakeoverStatus | null;
  diagnostics: AgentDiagnosticNotice[];
  localizedName: string;
  keyword: string;
}

/**
 * Pure render-model derivations for the page: localized manifest text, section
 * gates, notice groups and the provider hint lines.
 */
export function useAgentPageView({
  agent,
  status,
  diagnostics,
  localizedName,
  keyword,
}: UseAgentPageViewOptions) {
  const { t, i18n } = useTranslation();

  return React.useMemo(() => {
    const officialAccountsMode = agent?.capabilities?.officialAccounts?.mode ?? 'none';
    const localizedDescription = agent
      ? localizedNoticeText(agent.descriptionI18n, i18n.language) || agent.description
      : '';
    // Layered CLIs may declare only `instructionTargets` (no single
    // `library.instructions`). The first non-empty target is the file the
    // backend writes by default, so it must satisfy the prompt gate too.
    const firstPromptTarget =
      agent?.library?.instructionTargets?.find((path) => path.trim() !== '')?.trim()
      || agent?.library?.instructions?.trim()
      || '';
    // The manifest must opt in twice: the capability gates the section and a
    // declared writable target names the file the backend may write.
    const promptEnabled = agent?.capabilities?.prompt === true && firstPromptTarget !== '';
    // Declared `sessions` roots take precedence: the plugin exports its own
    // parsing functions and the shared manager addresses it as `agent:<id>`.
    // Otherwise `sessionTool` must name a provider the shared backend knows;
    // a typo hides the section instead of mounting a panel that fails.
    const sessionTool = agent?.sessions?.hasRoots
      ? (`agent:${agent.id}` as const)
      : agent?.capabilities?.sessionTool;
    const sessionManagerEnabled = isSessionTool(sessionTool);
    const { warnings, errors } = groupAgentDiagnostics(diagnostics, officialAccountsMode);
    // `takeover_applied` is the normal state: the applied card's tag owns that
    // fact, so no persistent banner. Only abnormal takeover states need a line
    // under the description (stopped gateway, drifted files, missing backups…).
    const takeoverWarning = status
      && status.state !== 'not_taken_over'
      && status.state !== 'takeover_applied'
      ? status
      : null;
    // `gateway_only` routes every provider through the gateway; `single_active`
    // can write a matching protocol directly and only sends the rest through
    // the gateway. The hint must state that difference — the old "everything
    // goes through the gateway" sentence was wrong for the latter.
    const providerMode = agent?.providers?.mode ?? 'gateway_only';
    const providerHint = providerMode === 'single_active'
      ? t('agentCli.providerHintDirect')
      : t('agentCli.providerHint');
    const hintLines = buildHintLines([
      agent?.notice ?? '',
      providerHint,
      // The conflict warning stays inside the official-account card, but the
      // restart requirement applies to every gateway apply and has no other home.
      t('agentCli.restartHint', { tool: localizedName }),
    ]);

    return {
      officialAccountsMode,
      localizedDescription,
      firstPromptTarget,
      promptEnabled,
      // The shared panel only mounts when `isSessionTool` accepted the id;
      // narrow the value here so the page can pass it without a second guard.
      sessionTool: (sessionManagerEnabled ? sessionTool : null) as SessionToolRef | null,
      sessionManagerEnabled,
      warningDiagnostics: warnings,
      alertDiagnostics: errors,
      takeoverWarning,
      hintLines,
      showDetectOfficialCard:
        officialAccountsMode === 'detect' && keyword.trim() === '',
      previewConfigEnabled: agent?.capabilities?.previewConfig === true,
      commonConfigEnabled: agent?.capabilities?.commonConfig === true,
      batchTestEnabled: agent?.capabilities?.providerList?.batchTest === true,
      dragSortEnabled: agent?.capabilities?.providerList?.dragSort === true,
    };
  }, [agent, diagnostics, i18n.language, keyword, localizedName, status, t]);
}
