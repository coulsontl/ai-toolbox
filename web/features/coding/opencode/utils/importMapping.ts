import type { CcSwitchProviderCandidate } from '@/services/ccSwitchApi';
import type { OpenCodeModel, OpenCodeProvider } from '@/types/opencode';
import { findPresetModelById } from '../../../../constants/presetModels.ts';
import { normalizeVariantsForProviderNpm } from '../../../../utils/openCodeVariantCompat.ts';

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);

const hasEntries = (value: Record<string, unknown> | undefined): boolean =>
  !!value && Object.keys(value).length > 0;

const hasNonEmptyArray = (value: unknown): boolean => Array.isArray(value) && value.length > 0;

/**
 * Fill missing capability fields of one OpenCode model from the preset catalog.
 *
 * Explicit fields from the source config always win; variants coming from a
 * preset are normalized for the target provider npm (the openai-compatible ->
 * reasoningEffort conversion, see `opencode/AGENTS.md`).
 */
const enrichOpenCodeModel = (
  modelId: string,
  rawModel: Record<string, unknown>,
  providerNpm?: string,
): OpenCodeModel => {
  const preset = findPresetModelById(modelId, providerNpm);
  if (!preset) {
    return { ...rawModel };
  }

  const model: Record<string, unknown> = { ...rawModel };

  const rawName = typeof model.name === 'string' ? model.name.trim() : '';
  if ((!rawName || rawName === modelId.trim()) && preset.name) {
    model.name = preset.name;
  }

  const rawLimit = isRecord(model.limit) ? model.limit : undefined;
  const rawContextLimit = typeof rawLimit?.context === 'number' ? rawLimit.context : undefined;
  const rawOutputLimit = typeof rawLimit?.output === 'number' ? rawLimit.output : undefined;
  if (!rawLimit) {
    if (preset.contextLimit !== undefined && preset.outputLimit !== undefined) {
      model.limit = { context: preset.contextLimit, output: preset.outputLimit };
    }
  } else {
    // OpenCode requires `limit` to carry both sides whenever it exists; fill
    // only the missing side so an explicit value is never overwritten.
    const contextLimit = rawContextLimit ?? preset.contextLimit;
    const outputLimit = rawOutputLimit ?? preset.outputLimit;
    if (
      contextLimit !== undefined
      && outputLimit !== undefined
      && (rawContextLimit === undefined || rawOutputLimit === undefined)
    ) {
      model.limit = {
        ...rawLimit,
        context: contextLimit,
        output: outputLimit,
      };
    }
  }

  const hasExplicitModalities = isRecord(model.modalities)
    && (hasNonEmptyArray(model.modalities.input) || hasNonEmptyArray(model.modalities.output));
  if (!hasExplicitModalities && preset.modalities) {
    model.modalities = { ...preset.modalities };
  }

  if (typeof model.reasoning !== 'boolean' && typeof preset.reasoning === 'boolean') {
    model.reasoning = preset.reasoning;
  }
  if (typeof model.attachment !== 'boolean' && typeof preset.attachment === 'boolean') {
    model.attachment = preset.attachment;
  }
  if (typeof model.tool_call !== 'boolean' && typeof preset.tool_call === 'boolean') {
    model.tool_call = preset.tool_call;
  }
  if (typeof model.temperature !== 'boolean' && typeof preset.temperature === 'boolean') {
    model.temperature = preset.temperature;
  }

  if (!hasEntries(isRecord(model.options) ? model.options : undefined) && hasEntries(preset.options)) {
    model.options = { ...preset.options };
  }

  const hasExplicitVariants = isRecord(model.variants) && hasEntries(model.variants);
  if (!hasExplicitVariants && hasEntries(preset.variants)) {
    const normalizedVariants = normalizeVariantsForProviderNpm(preset.variants, providerNpm);
    if (hasEntries(normalizedVariants)) {
      model.variants = normalizedVariants;
    }
  }

  return model as OpenCodeModel;
};

/**
 * Convert a CC Switch OpenCode candidate into an OpenCode provider.
 *
 * The candidate's `settingsConfig` is the provider definition itself (`npm`,
 * `options`, `models`, ...). Explicit model fields are preserved and missing
 * capability metadata is filled from the preset catalog by model id.
 */
export const extractOpenCodeProviderFromCcSwitch = (
  candidate: CcSwitchProviderCandidate,
): OpenCodeProvider | null => {
  let parsed: unknown;
  try {
    parsed = typeof candidate.settingsConfig === 'string'
      ? JSON.parse(candidate.settingsConfig)
      : candidate.settingsConfig;
  } catch {
    return null;
  }
  if (!isRecord(parsed)) {
    return null;
  }
  const hasProviderShape = 'npm' in parsed
    || 'name' in parsed
    || 'options' in parsed
    || 'models' in parsed
    || 'whitelist' in parsed
    || 'blacklist' in parsed;
  if (!hasProviderShape) {
    return null;
  }

  const providerNpm = typeof parsed.npm === 'string' && parsed.npm.trim()
    ? parsed.npm.trim()
    : undefined;
  const rawModels = isRecord(parsed.models) ? parsed.models : {};
  const models: Record<string, OpenCodeModel> = {};
  for (const [modelId, rawModel] of Object.entries(rawModels)) {
    models[modelId] = enrichOpenCodeModel(
      modelId,
      isRecord(rawModel) ? rawModel : {},
      providerNpm,
    );
  }

  return {
    ...(parsed as OpenCodeProvider),
    ...(providerNpm ? { npm: providerNpm } : {}),
    models,
  };
};
