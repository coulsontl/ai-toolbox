import type { AgentOfficialAccount } from '@/services/pluginAgentsApi';

/** Optional driver metadata the details modal can render, in display order. */
export type AgentOfficialAccountDetailFieldKey =
  | 'projectId'
  | 'planType'
  | 'limit5h'
  | 'limit5hResetAt'
  | 'limitWeekly'
  | 'limitWeeklyResetAt'
  | 'tokenExpiresAt';

export interface AgentOfficialAccountDetailField {
  key: AgentOfficialAccountDetailFieldKey;
  value: string;
}

/**
 * Reset/expiry fields arrive as strings: the generic DTO keeps epoch seconds
 * as strings so drivers can also supply RFC3339 values without changing type.
 */
export function formatAgentAccountTimestamp(value: string): string {
  const numeric = value.trim();
  if (/^\d+$/.test(numeric)) {
    return new Date(Number(numeric) * 1000).toLocaleString();
  }
  const date = new Date(numeric);
  return Number.isNaN(date.getTime()) ? numeric : date.toLocaleString();
}

const nonEmpty = (value?: string | null): string | undefined => {
  const trimmed = value?.trim();
  return trimmed ? trimmed : undefined;
};

/**
 * The optional metadata rows the details modal renders.
 *
 * Only fields the driver actually published are returned. File-snapshot
 * accounts (third-party plugin CLIs) carry no plan/quota/token metadata, and a
 * full screen of "-" rows would describe nothing; Antigravity accounts publish
 * these fields and therefore show them all. The account label row is **not**
 * part of this list because the modal always renders it.
 */
export function getAgentOfficialAccountDetailFields(
  account: AgentOfficialAccount,
): AgentOfficialAccountDetailField[] {
  const fields: AgentOfficialAccountDetailField[] = [];
  const pushText = (
    key: AgentOfficialAccountDetailFieldKey,
    value?: string | null,
  ) => {
    const text = nonEmpty(value);
    if (text) {
      fields.push({ key, value: text });
    }
  };
  const pushTimestamp = (
    key: AgentOfficialAccountDetailFieldKey,
    value?: string | null,
  ) => {
    const text = nonEmpty(value);
    if (text) {
      fields.push({ key, value: formatAgentAccountTimestamp(text) });
    }
  };

  pushText('projectId', account.projectId);
  pushText('planType', account.planType);
  pushText('limit5h', account.limit5hText);
  pushTimestamp('limit5hResetAt', account.limit5hResetAt);
  pushText('limitWeekly', account.limitWeeklyText);
  pushTimestamp('limitWeeklyResetAt', account.limitWeeklyResetAt);
  pushTimestamp('tokenExpiresAt', account.tokenExpiresAt);

  return fields;
}
