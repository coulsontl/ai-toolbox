/**
 * Pure helpers behind the prompt-persona workspace.
 *
 * The persona engine lives in Rust (`tauri/src/plugins/personas.rs`); this
 * module only mirrors its markdown/frontmatter parsing, id validation and a
 * few label/summary helpers so the UI can stay deterministic and testable
 * without React or Tauri.
 */

import type { TFunction } from 'i18next';
import type {
  PersonaAppendPosition,
  PersonaApplyTarget,
  PersonaMode,
  PersonaScopeMode,
  PersonaSettings,
} from '@/services';

/** Parsed YAML frontmatter of a persona markdown document. */
export interface PersonaFrontmatter {
  /** The document started with a `---` block. */
  hasFrontmatter: boolean;
  /** Explicit id, empty when the block has none. */
  id: string;
  /** `name`, falling back to `title`. */
  name: string;
  /** `description`, falling back to `desc`. */
  description: string;
  /** Numeric sorting weight from `order`; `null` when absent or invalid. */
  order: number | null;
  /** Tool globs from `harness`; empty means any tool. */
  harness: string[];
  /** Model globs from `model`; empty means any model. */
  model: string[];
  /** Document body with the frontmatter block removed and trimmed. */
  body: string;
}

const PERSONA_ID_PATTERN = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$/;

const RESERVED_PERSONA_IDS = new Set(['active', '.active', '..']);

/** Frontmatter keys whose value is a tool/model glob list. */
const GLOB_LIST_KEYS = new Set(['harness', 'model']);

const EMPTY_FRONTMATTER: PersonaFrontmatter = {
  hasFrontmatter: false,
  id: '',
  name: '',
  description: '',
  order: null,
  harness: [],
  model: [],
  body: '',
};

const unquoteFrontmatterValue = (value: string): string =>
  value.trim().replace(/^['"]|['"]$/g, '');

/**
 * Whether a candidate frontmatter block contains at least one field.
 *
 * A plain Markdown rule pair (`---\n第一节\n---\n第二节`) must not look like
 * YAML metadata. Accept `key: value` lines and block sequences (`key:` then
 * `- item`), mirroring the Rust importer's non-empty-mapping requirement.
 */
const hasFrontmatterFields = (head: string): boolean => {
  let pendingListKey = false;
  for (const line of head.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed) {
      continue;
    }
    if (pendingListKey && trimmed.startsWith('- ')) {
      return true;
    }
    pendingListKey = false;
    const separator = line.indexOf(':');
    if (separator <= 0) {
      continue;
    }
    const key = line.slice(0, separator).trim();
    if (!/^[a-zA-Z0-9_-]+$/.test(key)) {
      continue;
    }
    const value = line.slice(separator + 1).trim();
    if (value) {
      return true;
    }
    pendingListKey = true;
  }
  return false;
};

/**
 * Split a markdown document into its leading YAML frontmatter block and body.
 *
 * Mirrors `split_frontmatter` in the Rust store: the block must start at byte
 * zero, close on a complete `---` line, and contain at least one field.
 * Anything else is ordinary Markdown and is returned unchanged.
 */
const splitFrontmatter = (raw: string): { head: string; body: string; found: boolean } => {
  const normalized = raw.replace(/\r\n/g, '\n');
  if (!normalized.startsWith('---\n')) {
    return { head: '', body: normalized.trim(), found: false };
  }
  const rest = normalized.slice(4);
  // The closing delimiter must be a complete `---` line: `\n---` followed by
  // a newline or the end of the document. A body line like `---not-a-close`
  // or a `----` rule must not terminate the frontmatter early.
  const close = /\n---(?:\n|$)/.exec(rest);
  if (!close) {
    return { head: '', body: normalized.trim(), found: false };
  }
  const head = rest.slice(0, close.index).trim();
  if (!hasFrontmatterFields(head)) {
    return { head: '', body: normalized.trim(), found: false };
  }
  return {
    head,
    body: rest.slice(close.index + close[0].length).trim(),
    found: true,
  };
};

/** Return the markdown body with a leading frontmatter block removed. */
export const stripPersonaFrontmatter = (raw: string): string => splitFrontmatter(raw).body;

/** Split an inline (`[a, b]`) or comma-separated frontmatter glob value. */
const parseFrontmatterGlobValue = (value: string): string[] => {
  const trimmed = value.trim();
  if (!trimmed) {
    return [];
  }
  const inner = trimmed.startsWith('[') && trimmed.endsWith(']')
    ? trimmed.slice(1, -1)
    : trimmed;
  return inner
    .split(',')
    .map((item) => unquoteFrontmatterValue(item))
    .filter(Boolean);
};

const parseFrontmatterOrder = (value: string | undefined): number | null => {
  if (!value) {
    return null;
  }
  const parsed = Number(unquoteFrontmatterValue(value));
  return Number.isFinite(parsed) ? parsed : null;
};

/**
 * Parse persona metadata from a markdown document.
 *
 * Reads flat `key: value` lines plus `harness` / `model` glob lists written
 * either inline (`[a, b]`, `a, b`) or as block sequences (`- item`). Nested
 * objects are ignored because they cannot be persona metadata.
 */
export const parsePersonaFrontmatter = (raw: string): PersonaFrontmatter => {
  const { head, body, found } = splitFrontmatter(raw);
  if (!found) {
    return { ...EMPTY_FRONTMATTER, body };
  }

  const metadata = new Map<string, string>();
  const globLists = new Map<string, string[]>();
  let currentGlobKey: string | null = null;
  for (const line of head.split('\n')) {
    const trimmedLine = line.trim();
    if (!trimmedLine) {
      continue;
    }
    if (trimmedLine.startsWith('- ')) {
      if (currentGlobKey) {
        const item = unquoteFrontmatterValue(trimmedLine.slice(2));
        if (item) {
          globLists.get(currentGlobKey)!.push(item);
        }
      }
      continue;
    }
    currentGlobKey = null;
    const separator = line.indexOf(':');
    if (separator <= 0) {
      continue;
    }
    const key = line.slice(0, separator).trim();
    if (!/^[a-zA-Z0-9_-]+$/.test(key)) {
      continue;
    }
    const value = line.slice(separator + 1).trim();
    if (GLOB_LIST_KEYS.has(key)) {
      globLists.set(key, parseFrontmatterGlobValue(value));
      currentGlobKey = key;
      continue;
    }
    if (!value || value.startsWith('[') || value.startsWith('{')) {
      continue;
    }
    metadata.set(key, unquoteFrontmatterValue(value));
  }

  return {
    hasFrontmatter: true,
    id: metadata.get('id') ?? '',
    name: metadata.get('name') ?? metadata.get('title') ?? '',
    description: metadata.get('description') ?? metadata.get('desc') ?? '',
    order: parseFrontmatterOrder(metadata.get('order')),
    harness: globLists.get('harness') ?? [],
    model: globLists.get('model') ?? [],
    body,
  };
};

/** Case-insensitive search over name, id and description. */
export const filterPersonas = <T extends Pick<PersonaRecordLike, 'id' | 'name' | 'description'>>(
  list: T[],
  query: string,
): T[] => {
  const needle = query.trim().toLowerCase();
  if (!needle) {
    return list;
  }
  return list.filter((persona) => (
    persona.id.toLowerCase().includes(needle)
    || persona.name.toLowerCase().includes(needle)
    || persona.description.toLowerCase().includes(needle)
  ));
};

interface PersonaRecordLike {
  id: string;
  name: string;
  description: string;
}

/** True when the id satisfies the Rust validator (`validate_persona_id`). */
export const isValidPersonaId = (id: string): boolean => {
  const trimmed = id.trim();
  return PERSONA_ID_PATTERN.test(trimmed)
    && !trimmed.includes('..')
    && !RESERVED_PERSONA_IDS.has(trimmed);
};

/**
 * Derive a safe id from a display name or file stem.
 *
 * Used only to prefill the import dialog; the Rust importer performs the same
 * normalization again before storing.
 */
export const sanitizePersonaId = (value: string): string => {
  const raw = value
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, '-')
    .replace(/^-+|-+$/g, '');
  if (!raw || RESERVED_PERSONA_IDS.has(raw)) {
    return '';
  }
  const withPrefix = /^[a-z0-9]/.test(raw) ? raw : `p-${raw}`;
  return withPrefix.slice(0, 64).replace(/[^a-z0-9._-]+$/g, '');
};

/** Number of tools with a persona or mode override. */
export const countPersonaOverrides = (
  settings: Pick<PersonaSettings, 'overrides'>,
): number => Object.values(settings.overrides ?? {}).filter((entry) => (
  Boolean(entry?.personaId?.trim()) || Boolean(entry?.mode?.trim())
)).length;

/** Number of CLIs whose global prompt presets follow the active persona. */
export const countPersonaPromptSyncTargets = (
  settings: Pick<PersonaSettings, 'syncPromptClis'>,
): number => (settings.syncPromptClis ?? []).length;

/**
 * Split a comma-separated glob input into a clean list.
 *
 * Accepts English and Chinese commas plus newlines; blanks and duplicates are
 * dropped so `formatGlobListInput` can round-trip the result.
 */
export const parseGlobListInput = (raw: string): string[] => {
  const seen = new Set<string>();
  const items: string[] = [];
  for (const part of raw.split(/[,，\n]/)) {
    const item = part.trim();
    if (!item || seen.has(item)) {
      continue;
    }
    seen.add(item);
    items.push(item);
  }
  return items;
};

/** Render a stored glob list back into the comma-separated input form. */
export const formatGlobListInput = (list?: string[]): string =>
  (list ?? [])
    .map((item) => item.trim())
    .filter(Boolean)
    .join(', ');

/** Gateway target keys whose override points at this persona. */
export const findPersonaOverrideReferrers = (
  settings: Pick<PersonaSettings, 'overrides'>,
  personaId: string,
): string[] => Object.entries(settings.overrides ?? {})
  .filter(([, entry]) => entry?.personaId?.trim() === personaId)
  .map(([key]) => key);

/** Summary of what a batch persona deletion would touch. */
export interface PersonaBatchDeleteSummary<
  T extends Pick<PersonaRecordLike, 'id' | 'name'> = Pick<PersonaRecordLike, 'id' | 'name'>,
> {
  /** Selected ids within the currently visible list. */
  targetIds: string[];
  /** Matching records in display order. */
  targets: T[];
  /** How many personas remain across the full list after deletion. */
  remainingCount: number;
  /** True when at least one persona is selected and at least one remains. */
  canDelete: boolean;
  /** True when deleting `targetIds` would leave zero personas. */
  violatesLastGuard: boolean;
  /** True when `settings.activePersonaId` is inside `targetIds`. */
  includesActive: boolean;
  /** Gateway target keys whose override points at any persona in `targetIds`. */
  overrideReferrers: string[];
}

/**
 * Derive the effective targets and guard flags for a multi-select deletion.
 *
 * Only currently visible selected items are targeted so a hidden search filter
 * never deletes personas the user cannot see, while the "keep at least one"
 * guard is evaluated against the full persona list.
 */
export const summarizePersonaBatchDelete = <
  T extends Pick<PersonaRecordLike, 'id' | 'name'>,
>(
  allPersonas: T[],
  visiblePersonas: T[],
  selectedIds: ReadonlySet<string>,
  settings?: Pick<PersonaSettings, 'activePersonaId' | 'overrides'> | null,
): PersonaBatchDeleteSummary<T> => {
  const targets = visiblePersonas.filter((persona) => selectedIds.has(persona.id));
  const targetIds = targets.map((persona) => persona.id);
  const targetIdSet = new Set(targetIds);
  const remainingCount = Math.max(0, allPersonas.length - targetIdSet.size);
  const violatesLastGuard = targetIdSet.size > 0 && remainingCount < 1;
  const activeId = settings?.activePersonaId?.trim() || '';
  const includesActive = Boolean(activeId && targetIdSet.has(activeId));
  const overrideReferrers = Object.entries(settings?.overrides ?? {})
    .filter(([, entry]) => {
      const refId = entry?.personaId?.trim();
      return Boolean(refId && targetIdSet.has(refId));
    })
    .map(([key]) => key);

  return {
    targetIds,
    targets,
    remainingCount,
    canDelete: targetIds.length > 0 && !violatesLastGuard,
    violatesLastGuard,
    includesActive,
    overrideReferrers,
  };
};

/**
 * Scope/override keys that no longer match a known gateway target.
 *
 * Historical settings can keep keys for removed tools or currently invisible
 * targets; the drawer offers a one-click cleanup for them.
 */
export const findStalePersonaTargetKeys = (
  settings: Pick<PersonaSettings, 'scopeTargets' | 'overrides'>,
  knownTargetKeys: string[],
): string[] => {
  const known = new Set(knownTargetKeys);
  const stale: string[] = [];
  const seen = new Set<string>();
  const consider = (key: string) => {
    if (known.has(key) || seen.has(key)) {
      return;
    }
    seen.add(key);
    stale.push(key);
  };
  for (const key of settings.scopeTargets ?? []) {
    consider(key);
  }
  for (const key of Object.keys(settings.overrides ?? {})) {
    consider(key);
  }
  return stale;
};

/** Localized label for a CLI global prompt target's file layer. */
export const personaPromptLayerLabel = (
  layer: string | undefined,
  t: TFunction,
): string => {
  if (layer === 'system') {
    return t('plugins.personas.promptLayer.system');
  }
  if (layer === 'rules') {
    return t('plugins.personas.promptLayer.rules');
  }
  if (layer === 'user_context') {
    return t('plugins.personas.promptLayer.userContext');
  }
  return layer ?? '';
};

type PersonaScopeSummaryInput =
  Pick<PersonaSettings, 'scopeMode' | 'scopeTargets' | 'overrides'>
  & Partial<Pick<PersonaSettings, 'applyTarget' | 'syncPromptClis'>>;

/** Localized one-line description of the current global scope. */
export const formatPersonaScopeSummary = (
  settings: PersonaScopeSummaryInput,
  t: TFunction,
): string => {
  const overrideCount = countPersonaOverrides(settings);
  let summary: string;
  if (settings.scopeMode === 'include') {
    summary = t('plugins.personas.scope.summaryInclude', {
      count: settings.scopeTargets.length,
      overrides: overrideCount,
    });
  } else if (settings.scopeMode === 'exclude') {
    summary = t('plugins.personas.scope.summaryExclude', {
      count: settings.scopeTargets.length,
      overrides: overrideCount,
    });
  } else {
    summary = overrideCount > 0
      ? t('plugins.personas.scope.summaryAllOverrides', { count: overrideCount })
      : t('plugins.personas.scope.summaryAll');
  }

  if (settings.applyTarget !== 'gateway_and_prompts') {
    return summary;
  }
  return `${summary} · ${t('plugins.personas.scope.summaryPromptSync', {
    count: countPersonaPromptSyncTargets({ syncPromptClis: settings.syncPromptClis ?? [] }),
  })}`;
};

/** Label for the compact "how personas apply" segmented control. */
export const personaApplyTargetLabel = (
  target: PersonaApplyTarget,
  t: TFunction,
): string => (
  target === 'gateway_and_prompts'
    ? t('plugins.personas.applyTarget.gatewayAndPrompts')
    : t('plugins.personas.applyTarget.gatewayOnly')
);

export const personaModeLabel = (mode: PersonaMode, t: TFunction): string => {
  if (mode === 'strict') {
    return t('plugins.personas.mode.strict');
  }
  if (mode === 'append') {
    return t('plugins.personas.mode.append');
  }
  if (mode === 'off') {
    return t('plugins.personas.mode.off');
  }
  return t('plugins.personas.mode.replace');
};

export const personaModeDescription = (mode: PersonaMode, t: TFunction): string => {
  if (mode === 'strict') {
    return t('plugins.personas.mode.strictHint');
  }
  if (mode === 'append') {
    return t('plugins.personas.mode.appendHint');
  }
  if (mode === 'off') {
    return t('plugins.personas.mode.offHint');
  }
  return t('plugins.personas.mode.replaceHint');
};

export const personaScopeModeLabel = (mode: PersonaScopeMode, t: TFunction): string => {
  if (mode === 'include') {
    return t('plugins.personas.scope.modeInclude');
  }
  if (mode === 'exclude') {
    return t('plugins.personas.scope.modeExclude');
  }
  return t('plugins.personas.scope.modeAll');
};

export const personaAppendPositionLabel = (
  position: PersonaAppendPosition,
  t: TFunction,
): string => (
  position === 'append'
    ? t('plugins.personas.scope.append')
    : t('plugins.personas.scope.prepend')
);

/** The four wire protocols the preview dialog can exercise. */
export type PersonaPreviewProtocol =
  | 'anthropic'
  | 'openai_chat'
  | 'openai_responses'
  | 'gemini';

/**
 * Ready-to-run sample requests for the effect preview.
 *
 * Each body resembles what the corresponding CLI sends, including the system
 * prompt carriers the persona rewrite targets (`system` blocks with
 * `cache_control`, `system`/`developer` chat messages, Responses
 * `instructions` and Gemini `systemInstruction`).
 */
export const DEFAULT_PREVIEW_SAMPLES: Record<
  PersonaPreviewProtocol,
  Record<string, unknown>
> = {
  anthropic: {
    model: 'claude-sonnet-4-5',
    max_tokens: 4096,
    stream: true,
    system: [
      {
        type: 'text',
        text: "You are Claude Code, Anthropic's official CLI tool for Claude. You help users with software engineering tasks.",
        cache_control: { type: 'ephemeral' },
      },
    ],
    messages: [
      {
        role: 'user',
        content: '帮我审阅一下这个 PR 的改动，重点看错误处理。',
      },
    ],
    tools: [
      {
        name: 'read_file',
        description: 'Read a file from the workspace.',
        input_schema: {
          type: 'object',
          properties: { path: { type: 'string' } },
          required: ['path'],
        },
      },
    ],
  },
  openai_chat: {
    model: 'gpt-5.1',
    stream: true,
    messages: [
      {
        role: 'developer',
        content: 'You are a helpful coding assistant. Follow the repository conventions.',
      },
      {
        role: 'user',
        content: '总结一下这次提交引入的回归风险。',
      },
    ],
    temperature: 0.2,
  },
  openai_responses: {
    model: 'gpt-5.1-codex',
    stream: true,
    instructions: "You are Codex, OpenAI's coding agent. You work in the user's terminal.",
    input: [
      {
        role: 'user',
        content: [
          {
            type: 'input_text',
            text: '定位一下这个测试为什么会偶发失败。',
          },
        ],
      },
    ],
    tools: [
      {
        type: 'function',
        name: 'shell',
        description: 'Run a shell command.',
        parameters: {
          type: 'object',
          properties: { command: { type: 'string' } },
          required: ['command'],
        },
      },
    ],
  },
  gemini: {
    model: 'gemini-2.5-pro',
    systemInstruction: {
      parts: [
        {
          text: 'You are Gemini CLI, an interactive CLI agent specializing in software engineering tasks.',
        },
      ],
    },
    contents: [
      {
        role: 'user',
        parts: [{ text: '解释一下这个函数的时间复杂度。' }],
      },
    ],
    generationConfig: {
      temperature: 0.3,
      maxOutputTokens: 4096,
    },
  },
};

/** The built-in sample body as pretty JSON ready for the editor. */
export const personaPreviewSampleText = (protocol: PersonaPreviewProtocol): string =>
  JSON.stringify(DEFAULT_PREVIEW_SAMPLES[protocol], null, 2);
