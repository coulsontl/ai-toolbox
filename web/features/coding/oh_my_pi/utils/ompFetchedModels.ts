import type { FetchedModel } from '../../../../components/common/FetchModelsModal/types.ts';
import type { PresetModel } from '../../../../constants/presetModels.ts';
import { PI_INPUT_TYPES } from '../../../../utils/piModelMetadata.ts';
import { buildOmpThinkingFromPreset } from '../../../../utils/ompModelMetadata.ts';
import { normalizePiModelCost } from '../../../../utils/piModelCost.ts';

/**
 * Build an OMP model from a preset, keeping the upstream model id verbatim.
 *
 * OMP expresses thinking levels as `thinking: { efforts, defaultLevel }` (via
 * buildOmpThinkingFromPreset) — not Pi's `thinkingLevelMap`, which the page
 * drops on save. Preset matching is case-insensitive for capability
 * enrichment only; never rewrite the upstream id casing.
 */
export const buildOmpModelFromPreset = (
  preset: PresetModel,
  modelId: string,
  fallbackName: string,
  api?: string,
): Record<string, unknown> => {
  const inputTypes = (preset.modalities?.input ?? []).filter((inputType) => PI_INPUT_TYPES.has(inputType));
  const piCost = normalizePiModelCost(preset.cost);
  const ompThinking = buildOmpThinkingFromPreset(preset.variants, api);

  return {
    id: modelId,
    name: preset.name || fallbackName,
    ...(preset.reasoning !== undefined ? { reasoning: preset.reasoning } : {}),
    ...(inputTypes.length > 0 ? { input: inputTypes } : {}),
    ...(preset.contextLimit ? { contextWindow: preset.contextLimit } : {}),
    ...(preset.outputLimit ? { maxTokens: preset.outputLimit } : {}),
    ...(piCost !== undefined ? { cost: piCost } : {}),
    ...(ompThinking !== undefined ? { thinking: ompThinking } : {}),
  };
};

/**
 * Convert a fetched upstream model into an OMP models entry.
 * Preset metadata enriches capabilities but never rewrites model id casing.
 */
export const buildFetchedOmpModel = (
  fetchedModel: FetchedModel,
  matchedPresetModel?: PresetModel | null,
  api?: string,
): Record<string, unknown> => {
  if (matchedPresetModel) {
    return buildOmpModelFromPreset(
      matchedPresetModel,
      fetchedModel.id,
      fetchedModel.name || fetchedModel.id,
      api,
    );
  }
  return {
    id: fetchedModel.id,
    ...(fetchedModel.name ? { name: fetchedModel.name } : {}),
  };
};

/** Map OMP provider api string to preset SDK npm group. */
export function ompApiToSdkName(api?: string): string {
  switch (api) {
    case 'anthropic-messages':
    case 'bedrock-converse-stream':
      return '@ai-sdk/anthropic';
    case 'google-generative-ai':
    case 'google-gemini-cli':
    case 'google-vertex':
      return '@ai-sdk/google';
    case 'openai-responses':
    case 'openai-codex-responses':
    case 'azure-openai-responses':
      return '@ai-sdk/openai';
    default:
      return '@ai-sdk/openai-compatible';
  }
}
