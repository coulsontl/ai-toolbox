import type { ReactNode } from 'react';

/**
 * Where the section is hosted, which is the *only* styling axis the callers
 * genuinely disagreed on:
 *
 * - `embedded` — the section is a block inside a provider card (Codex, Kimi).
 *   It needs a separator above it so it does not read as part of the meta line,
 *   its rows indent under the collapsible title, and the empty state is a plain
 *   line: an illustration in the middle of a card pushes the model list below
 *   it off the fold.
 * - `standalone` — the section owns its card (ZCode, which has no official
 *   provider row to hang off), so it needs no separator and the empty state
 *   gets the standard `Empty` illustration.
 *
 * This is a real difference carried by the two original implementations, not a
 * knob: keep new values out unless a third host shape actually appears.
 */
export type OfficialAccountsSectionVariant = 'embedded' | 'standalone';

/**
 * One account row, resolved to display data.
 *
 * Every string here is already formatted and translated by the caller's mapping
 * layer: quota lines, plan names and identity labels are CLI-specific, and the
 * section must not learn any CLI's storage shape (same boundary as
 * `providerCardVariants`: the shared component owns layout, the caller owns the
 * meaning of the fields).
 */
export interface OfficialAccountRowView {
  id: string;
  /** Display name — an email, a username, or the caller's fallback wording. */
  label: string;
  /** Short kind tag, e.g. the caller's wording for "local" or "OAuth". */
  kindTag?: string;
  /** Optional subscription tier tag rendered beside the account name (e.g. PRO / ULTRA / FREE). */
  planTag?: {
    label: string;
    color?: string;
  };
  /** Secondary lines shown below the account name, separated by `|` (quotas, resets, etc.). */
  metaLines?: string[];
  /**
   * Optional compact secondary metadata row rendered under `metaLines` (e.g.
   * Codex reset schedule & reset cards). Omitted by CLIs that have nothing to
   * add; rendered only when the row has no `lastError`.
   */
  subMeta?: ReactNode;
  /**
   * The account the CLI is currently using. Drives the bold name and the
   * "default" tag. The caller must AND this with any state that hides runtime
   * state (Codex hides it during gateway takeover) before passing it in.
   */
  isApplied: boolean;
  /**
   * A login that is live on disk but has no stored snapshot. It cannot be
   * switched to (it *is* what is live) or deleted — it can only be saved.
   */
  isVirtual: boolean;
  /** Already-formatted refresh failure; replaces `metaLines` when present. */
  lastError?: string;
  /**
   * Per-row action availability. `undefined` keeps the legacy behavior (the
   * action renders whenever the host supplies its handler); generic plugin
   * accounts set these from `canRefresh` / `canLogin`.
   */
  canRefresh?: boolean;
  canSave?: boolean;
}

/** The row-level actions, named by what they do rather than where they sit. */
export type OfficialAccountAction = 'refresh' | 'details' | 'save' | 'apply' | 'delete';

export interface OfficialAccountPendingAction {
  accountId: string;
  action: OfficialAccountAction;
}

export interface OfficialAccountsSectionProps {
  variant: OfficialAccountsSectionVariant;
  /**
   * The heading's text — `官方账号` — for a `standalone` host, whose card *is*
   * this section and therefore draws the heading line itself.
   *
   * An `embedded` host passes nothing here: the heading belongs to the provider
   * card's name row, which that card builds from `OfficialAccountHeadingIcon`
   * and `OfficialAccountCount`.
   */
  headingTitle?: string;
  /**
   * Extra tags for a `standalone` host's heading line, rendered right after the
   * account count (`已应用` / `不参与代理`). An `embedded` host ignores them:
   * its heading is the provider card's own name row.
   */
  headingTags?: ReactNode;
  /**
   * The card-level action of a `standalone` host, rendered at the far end of
   * the heading line. The plugin CLI's managed-account card uses it for its
   * 「应用」 (switch the CLI back to the official configuration); hosts with no
   * card-level action pass nothing and keep the original heading layout.
   */
  headingAction?: ReactNode;
  /** The list's own title — `账号列表` — carried by every host, collapsible or not. */
  listTitle: string;
  /**
   * The block's explanation.
   *
   * A `standalone` host gets it under the heading, drawn here. An `embedded`
   * host renders the same sentence on the card's second line instead — where a
   * reader of that card looks for it — and passes nothing.
   */
  hint?: string;
  /**
   * Hover text for the switch action. Each CLI words it differently ("switch
   * Kimi to this account" / "switch ZCode to this account"), so it is passed in
   * rather than composed here — the section does not know the product name.
   */
  applyHint?: string;
  emptyText: string;
  accounts: OfficialAccountRowView[];
  /**
   * The sign-in entry, rendered at the far end of the *list's* title line — the
   * row it adds to. Injected as a node so the section never learns how many
   * OAuth providers a CLI has: Codex and Kimi pass a button, ZCode passes a
   * dropdown over its two providers.
   */
  loginAction?: ReactNode;
  /** Omit both to render the section uncollapsible (Codex, Kimi and ZCode collapse). */
  collapsed?: boolean;
  onToggleCollapsed?: () => void;
  /**
   * The one action currently in flight, if any. Carries the *kind* as well as
   * the row because two actions on two different rows can be pending at once
   * (Codex refreshes one account while saving another) and the spinner has to
   * land on the button that was actually pressed.
   */
  pending?: OfficialAccountPendingAction | null;
  /**
   * Withhold every row action. ZCode and Kimi set this while a login is in
   * flight: the login rewrites the same credential file the row actions touch,
   * so acting mid-login would race it.
   */
  actionsDisabled?: boolean;
  /**
   * Row actions, by fixed semantic rather than by placement. Each renders only
   * when its handler is supplied, so a CLI that has no such action simply does
   * not pass it.
   */
  onApply?: (account: OfficialAccountRowView) => void;
  onSaveLocal?: (account: OfficialAccountRowView) => void;
  onRefresh?: (account: OfficialAccountRowView) => void;
  onViewDetails?: (account: OfficialAccountRowView) => void;
  onDelete?: (account: OfficialAccountRowView) => void;
  /**
   * CLI-specific row actions, rendered right after 刷新 and before 详情.
   *
   * A render slot rather than another named action: Grok is the only CLI whose
   * account rows carry a sixth action (refresh the OAuth token), and naming it
   * would put Grok's semantics into a type every host shares. The handler keeps
   * its own `loading`, since only the caller knows which state marks which row.
   * The slot receives the resolved row, not the CLI's record: look the record up
   * by `account.id` inside the mapping layer.
   */
  renderExtraActions?: (account: OfficialAccountRowView) => React.ReactNode;
}