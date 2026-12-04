// Relative import: node:test loads this helper without the Vite `@` alias.
import {
  DEFAULT_GATEWAY_PRIVACY_MODEL,
  DEFAULT_GATEWAY_PRIVACY_MODEL_SCORE,
  type GatewayPrivacyModelSettings,
} from '../../../../services/gatewayPrivacyApi';
import type { GatewayPrivacyPolicyDraft } from './gatewayPrivacyDraft';

/**
 * Saved model name turned into a selection value. Older settings store `null`
 * for the built-in model, and a blank name is treated the same way.
 */
export function selectedPrivacyModelId(model: GatewayPrivacyModelSettings): string {
  return model.name?.trim() || DEFAULT_GATEWAY_PRIVACY_MODEL;
}

/** The Select always shows a concrete ID, so legacy blank names map to built-in. */
export function privacyModelSelectValue(model: GatewayPrivacyModelSettings): string {
  return selectedPrivacyModelId(model);
}

/**
 * Per-model threshold. A saved score wins; otherwise use the catalog entry's
 * default (plugin-declared minScore or the built-in 0.8).
 */
export function privacyModelScore(
  modelScores: Record<string, number>,
  modelId: string,
  catalogDefault: number = DEFAULT_GATEWAY_PRIVACY_MODEL_SCORE,
): number {
  return modelScores[modelId] ?? catalogDefault;
}

/** Selecting the built-in model stores `null`; plugin models store their full ID. */
export function withPrivacyModelSelected(
  draft: GatewayPrivacyPolicyDraft,
  modelId: string,
): GatewayPrivacyPolicyDraft {
  return {
    ...draft,
    model: {
      ...draft.model,
      name: modelId === DEFAULT_GATEWAY_PRIVACY_MODEL ? null : modelId,
    },
  };
}

/** Updates only the selected model's score and keeps every other score intact. */
export function withPrivacyModelScore(
  draft: GatewayPrivacyPolicyDraft,
  modelId: string,
  score: number,
): GatewayPrivacyPolicyDraft {
  return {
    ...draft,
    model_scores: { ...draft.model_scores, [modelId]: score },
  };
}
