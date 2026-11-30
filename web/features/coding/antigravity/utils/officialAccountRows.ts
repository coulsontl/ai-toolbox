import type { OfficialAccountRowView } from '@/features/coding/shared/officialAccounts';
import type { AntigravityOfficialAccount } from '@/types/antigravity';

/**
 * Antigravity 官方账号记录 -> 共享官方账号区块的行视图。
 *
 * 原生 Antigravity 页（`AntigravityProviderCard`）与插件版 agent 页
 * （`AgentOfficialAccountCard`）展示的是同一份账号存储，映射必须完全一致：
 * 计划标签、额度行、虚拟本地登录的文案都由这里决定，两边只负责各自的卡片外壳。
 */
export function buildAntigravityAccountRows(
  accounts: AntigravityOfficialAccount[],
  t: (key: string) => string,
): OfficialAccountRowView[] {
  const getPlanTag = (planType?: string): OfficialAccountRowView['planTag'] => {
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
      lastError: account.lastError || undefined,
    };
  });
}
