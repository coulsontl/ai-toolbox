import type {
  AgentDiagnosticNotice,
  AgentLocalizedText,
  AgentOfficialAccountsMode,
  AgentTakeoverState,
} from '@/services/pluginAgentsApi';

/** Resolve a manifest-provided text to the active UI language. */
export function localizedNoticeText(
  value: AgentLocalizedText | null | undefined,
  language: string,
): string {
  if (!value) {
    return '';
  }
  if (typeof value === 'string') {
    return value;
  }
  const preferred = language.toLowerCase().startsWith('zh') ? value.zh : value.en;
  return preferred ?? value.zh ?? value.en ?? '';
}

/**
 * Label for the abnormal takeover states only. `takeover_applied` is the
 * normal case and carries no page-level line; `not_taken_over` never renders.
 */
export function takeoverStateLabel(
  state: AgentTakeoverState,
  t: (key: string) => string,
): string {
  switch (state) {
    case 'gateway_stopped':
      return t('agentCli.state.gatewayStopped');
    case 'outdated_origin':
      return t('agentCli.state.outdatedOrigin');
    case 'drifted':
      return t('agentCli.state.drifted');
    case 'restore_unavailable':
      return t('agentCli.state.restoreUnavailable');
    default:
      return '';
  }
}

export interface AgentDiagnosticGroups {
  warnings: AgentDiagnosticNotice[];
  errors: AgentDiagnosticNotice[];
}

/**
 * Split diagnostics into the two page-level renderings.
 *
 * `google_login_conflict` never renders at page level: in `detect` mode the
 * official-account card's hint owns that sentence, and in `managed` mode the
 * managed official-account card and the backend handle switching directly, so
 * a second page-level line would only repeat the same fact.
 */
export function groupAgentDiagnostics(
  diagnostics: AgentDiagnosticNotice[],
  officialAccountsMode: AgentOfficialAccountsMode,
): AgentDiagnosticGroups {
  const officialAccountCardOwnsConflictNotice =
    officialAccountsMode === 'detect' || officialAccountsMode === 'managed';
  return {
    warnings: diagnostics.filter(
      (notice) => notice.level === 'warning'
        && !(notice.code === 'google_login_conflict' && officialAccountCardOwnsConflictNotice),
    ),
    errors: diagnostics.filter((notice) => notice.level === 'error'),
  };
}

/** Build the provider hint block: trimmed, non-empty, de-duplicated lines. */
export function buildHintLines(lines: Array<string | null | undefined>): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const text of lines) {
    const line = text?.trim();
    if (!line || seen.has(line)) {
      continue;
    }
    seen.add(line);
    result.push(line);
  }
  return result;
}
