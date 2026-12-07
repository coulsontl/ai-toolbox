import type { OfficialAccountRowView } from '@/features/coding/shared/officialAccounts';
import type { AgentOfficialAccount } from '@/services/pluginAgentsApi';
import { resolveEffectiveOfficialAccountQuota } from './agentOfficialAccountQuota.ts';

/**
 * Generic managed official account -> shared row view.
 *
 * The page and its card know nothing about which CLI produced the rows: plan
 * tags, quota lines and the virtual-login wording are derived from the generic
 * DTO only. The shared section owns the layout and the actions.
 */
export function buildAgentOfficialAccountRows(
  accounts: AgentOfficialAccount[],
  t: (key: string) => string,
): OfficialAccountRowView[] {
  const getPlanTag = (planType?: string | null): OfficialAccountRowView['planTag'] => {
    const trimmed = planType?.trim();
    if (!trimmed) {
      return undefined;
    }
    const upper = trimmed.toUpperCase();
    if (upper.includes('ULTRA')) {
      return { label: trimmed, color: 'purple' };
    }
    if (upper.includes('PRO')) {
      return { label: trimmed, color: 'blue' };
    }
    return { label: trimmed };
  };

  return accounts.map((account) => {
    const metaLines: string[] = [];
    // The note is the user's own way to tell a main account from a backup;
    // put it first so it stays readable even when quota lines wrap.
    const note = account.note?.trim();
    if (note) {
      metaLines.push(`${t('agentCli.officialAccounts.note')}: ${note}`);
    }

    const quota = resolveEffectiveOfficialAccountQuota(account);
    const estimatedReset = t('agentCli.officialAccounts.estimatedReset');
    if (quota.limit5hDisplay) {
      metaLines.push(
        `5h: ${quota.limit5hDisplay}${quota.hasLocallyRestored5h ? ` (${estimatedReset})` : ''}`,
      );
    }
    if (quota.limitWeeklyDisplay) {
      metaLines.push(
        `Weekly: ${quota.limitWeeklyDisplay}${quota.hasLocallyRestoredWeekly ? ` (${estimatedReset})` : ''}`,
      );
    } else if (!quota.limit5hDisplay && account.limitShortLabel) {
      metaLines.push(account.limitShortLabel);
    }

    return {
      id: account.id,
      label:
        account.email
        || (account.isVirtual
          ? t('agentCli.officialAccounts.local')
          : account.name),
      kindTag: account.isVirtual
        ? t('agentCli.officialAccounts.localTag')
        : undefined,
      planTag: getPlanTag(account.planType),
      metaLines,
      isApplied: account.isApplied,
      isVirtual: account.isVirtual,
      canRefresh: account.canRefresh,
      // Save adopts the live login; it is never about OAuth support.
      canSave: account.isVirtual,
      lastError: account.lastError || undefined,
    };
  });
}
