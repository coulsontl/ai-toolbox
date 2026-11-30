import type { ModelFormValues } from '@/components/common/ModelFormModal';
import type { AgentApiFormat, AgentModel } from '@/services/pluginAgentsApi';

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
