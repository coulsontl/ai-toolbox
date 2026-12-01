import type { ModelFormValues } from '@/components/common/ModelFormModal';
import type { FetchedModel } from '@/components/common/FetchModelsModal/types';
import type { PresetModel } from '../../../../constants/presetModels.ts';
import { findPresetModelById } from '../../../../constants/presetModels.ts';
import type { ProviderConnectivityInfo } from '@/features/coding/shared/providerConnectivity/ProviderConnectivityTestModal';
import type { OpenCodeProvider } from '@/types/opencode';
import type { AgentApiFormat, AgentModel, AgentProvider } from '@/services/pluginAgentsApi';

/**
 * Mapping between a stored agent model and the shared `ModelFormModal` values.
 *
 * Agent models only carry four editable facts beyond id/name: the two token
 * limits and the two capability booleans (`supportsImages` ↔ attachment,
 * `supportsThinking` ↔ reasoning).
 */
export function agentModelToFormValues(model: AgentModel): Partial<ModelFormValues> {
  return {
    id: model.id,
    name: model.name,
    contextLimit: model.maxContextTokens ?? undefined,
    outputLimit: model.maxOutputTokens ?? undefined,
    attachment: model.supportsImages,
    reasoning: model.supportsThinking,
  };
}

export function formValuesToAgentModel(values: ModelFormValues): AgentModel {
  // `nameRequired={false}` leaves the field untouched as `undefined` at
  // runtime even though the type marks it required.
  const id = (values.id ?? '').trim();
  const name = (values.name ?? '').trim();
  return {
    id,
    name: name || id,
    maxContextTokens: typeof values.contextLimit === 'number' ? values.contextLimit : null,
    maxOutputTokens: typeof values.outputLimit === 'number' ? values.outputLimit : null,
    supportsImages: values.attachment === true,
    supportsThinking: values.reasoning === true,
  };
}

/** SDK family whose preset catalogue fits a provider's wire format. */
export function agentModelNpmType(apiFormat: AgentApiFormat): string {
  if (apiFormat === 'anthropic') {
    return '@ai-sdk/anthropic';
  }
  if (apiFormat === 'gemini') {
    return '@ai-sdk/google';
  }
  return '@ai-sdk/openai';
}

/**
 * SDK family for the shared probe / model-discovery commands.
 *
 * Keep this separate from `agentModelNpmType`: the preset selector treats both
 * OpenAI formats as `@ai-sdk/openai`, but a chat-completions provider must be
 * probed on `/chat/completions` (`openai-compatible`), while a Responses
 * provider must be probed on `/responses` (`openai`). Reusing the preset
 * mapping here would test the wrong endpoint.
 */
export function agentConnectivityNpmType(apiFormat: AgentApiFormat): string {
  if (apiFormat === 'anthropic') {
    return '@ai-sdk/anthropic';
  }
  if (apiFormat === 'gemini') {
    return '@ai-sdk/google';
  }
  if (apiFormat === 'openai_responses') {
    return '@ai-sdk/openai';
  }
  return '@ai-sdk/openai-compatible';
}

/**
 * Build the input the shared `ProviderConnectivityTestModal` expects.
 *
 * Agent providers store one flat base URL, key and model list, so they map
 * directly onto the modal's provider-config shape. The shared probe then owns
 * the per-model request, result table and failed-model removal exactly as it
 * does for the native CLIs.
 */
export function buildAgentProviderConnectivityInfo(
  provider: AgentProvider,
): ProviderConnectivityInfo {
  const modelIds = provider.models.map((model) => model.id);
  const providerConfig: OpenCodeProvider = {
    npm: agentConnectivityNpmType(provider.apiFormat),
    name: provider.name,
    options: {
      baseURL: provider.baseUrl,
      ...(provider.apiKey.trim() ? { apiKey: provider.apiKey } : {}),
    },
    models: Object.fromEntries(modelIds.map((modelId) => [modelId, {}])),
  };
  return {
    providerId: provider.id,
    providerName: provider.name,
    providerConfig,
    modelIds,
  };
}

/**
 * Convert one row from the shared `FetchModelsModal` into an agent model.
 *
 * Presets supply the limits and capability flags that a `/models` response
 * never carries. The upstream id is copied verbatim; preset matching is
 * case-insensitive, so the provider keeps ownership of the id casing.
 */
export function buildFetchedAgentModel(
  fetchedModel: FetchedModel,
  matchedPresetModel?: PresetModel,
): AgentModel {
  const id = fetchedModel.id.trim();
  return {
    id,
    name: matchedPresetModel?.name?.trim() || fetchedModel.name?.trim() || id,
    maxContextTokens: matchedPresetModel?.contextLimit ?? null,
    maxOutputTokens: matchedPresetModel?.outputLimit ?? null,
    supportsImages: matchedPresetModel?.modalities?.input?.includes('image') ?? false,
    supportsThinking: matchedPresetModel?.reasoning === true,
  };
}

/**
 * Merge the shared fetch modal's selection into an agent provider's catalog.
 *
 * Existing rows keep their hand-edited values and their order; newly selected
 * rows are appended in the modal's display order. The modal's
 * `orderedModelIds` is not used to reorder the whole catalog on purpose:
 * agent rows support manual drag ordering, so applying a fetch must not undo
 * the user's arrangement.
 */
export function mergeFetchedAgentModels(
  currentModels: AgentModel[],
  selectedModels: FetchedModel[],
  removedModelIds: string[],
  apiFormat: AgentApiFormat,
): AgentModel[] {
  const removedIds = new Set(removedModelIds);
  const keptModels = currentModels.filter((model) => !removedIds.has(model.id));
  const seenIds = new Set(keptModels.map((model) => model.id));
  const addedModels: AgentModel[] = [];
  for (const fetchedModel of selectedModels) {
    const id = fetchedModel.id.trim();
    if (!id || seenIds.has(id)) {
      continue;
    }
    seenIds.add(id);
    addedModels.push(
      buildFetchedAgentModel(fetchedModel, findPresetModelById(id, agentModelNpmType(apiFormat))),
    );
  }
  return [...keptModels, ...addedModels];
}
