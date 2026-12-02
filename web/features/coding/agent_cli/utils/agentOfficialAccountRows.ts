import type { OfficialAccountRowView } from '@/features/coding/shared/officialAccounts';
import type { AgentOfficialAccount } from '@/services/pluginAgentsApi';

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
    if (account.limit5hText) {
      metaLines.push(`5h: ${account.limit5hText}`);
    }
    if (account.limitWeeklyText) {
      metaLines.push(`Weekly: ${account.limitWeeklyText}`);
    } else if (!account.limit5hText && account.limitShortLabel) {
      metaLines.push(account.limitShortLabel);
    }

    return {
      id: account.id,
      label:
        account.email
        || (account.isVirtual
          ? t('antigravity.provider.officialAccountLocal')
          : account.name),
      kindTag: account.isVirtual
        ? t('antigravity.provider.officialAccountLocalTag')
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
