import type { OpenCodeModelVariant } from '@/types/opencode';

/**
 * Preset models configuration for different AI SDK types.
 *
 * The canonical data lives in tauri/resources/preset_models.json.
 * On app startup the Rust backend loads the bundled defaults (or local
 * cache) and populates PRESET_MODELS, then the frontend background-
 * fetches the latest version from the remote repository.
 */

export interface PresetModel {
  id: string;
  name: string;
  contextLimit?: number;
  outputLimit?: number;
  modalities?: { input: string[]; output: string[] };
  cost?: {
    input?: number;
    output?: number;
    cacheRead?: number;
    cacheWrite?: number;
    cache_read?: number;
    cache_write?: number;
  };
  attachment?: boolean;
  reasoning?: boolean;
  tool_call?: boolean;
  temperature?: boolean;
  variants?: Record<string, OpenCodeModelVariant>;
  options?: Record<string, unknown>;
}

/** Status of the dynamically updatable models.dev catalog (L2). */
export interface ModelsDevCatalogStatus {
  source: 'cache' | 'bundled';
  updatedAt: string | null;
  providerCount: number;
  modelCount: number;
}

/** A models.dev catalog entry enriched with its upstream SDK and provider. */
export interface CatalogPresetModel extends PresetModel {
  npm: string;
  providerId: string;
}

/** Payload returned by the backend models.dev catalog commands. */
export interface ModelsDevCatalogPayload {
  status: ModelsDevCatalogStatus;
  models: CatalogPresetModel[];
}

/**
 * Remote URL for fetching the latest preset models JSON.
 * Points to the raw file in the main branch of the repository.
 */
export const PRESET_MODELS_REMOTE_URL =
  'https://raw.githubusercontent.com/coulsontl/ai-toolbox/main/tauri/resources/preset_models.json';

type PresetModelsListener = () => void;

/**
 * Preset models grouped by npm SDK type.
 *
 * Starts empty and is populated at startup from the Rust backend
 * (bundled defaults or local cache), then updated from remote.
 * Components that need reactive updates should subscribe to the
 * version change exposed below.
 */
export const PRESET_MODELS: Record<string, PresetModel[]> = {};

let presetModelsVersion = 0;
const presetModelsListeners = new Set<PresetModelsListener>();

export const getPresetModelsVersion = (): number => presetModelsVersion;

export const subscribePresetModels = (listener: PresetModelsListener): (() => void) => {
  presetModelsListeners.add(listener);
  return () => {
    presetModelsListeners.delete(listener);
  };
};

export const notifyPresetModelsUpdated = () => {
  presetModelsVersion += 1;
  presetModelsListeners.forEach((listener) => listener());
};

const normalizePresetModelId = (modelId: string): string => modelId.trim().toLowerCase();

/**
 * Dynamically updatable models.dev catalog (L2).
 *
 * Updated in place by `updateModelsDevCatalog` so existing imports stay valid.
 * Curated `PRESET_MODELS` (L1) always takes precedence over this catalog.
 */
export const MODELS_DEV_CATALOG_MODELS: CatalogPresetModel[] = [];

let modelsDevCatalogStatus: ModelsDevCatalogStatus | null = null;
const modelsDevCatalogById = new Map<string, CatalogPresetModel[]>();

const normalizeCatalogText = (value: unknown): string =>
  typeof value === 'string' ? value.trim().toLowerCase() : '';

const isValidCatalogModel = (model: unknown): model is CatalogPresetModel => {
  if (!model || typeof model !== 'object') {
    return false;
  }
  const candidate = model as Record<string, unknown>;
  return typeof candidate.id === 'string'
    && candidate.id.trim() !== ''
    && typeof candidate.name === 'string'
    && typeof candidate.npm === 'string'
    && candidate.npm.trim() !== ''
    && typeof candidate.providerId === 'string';
};

export const getModelsDevCatalogStatus = (): ModelsDevCatalogStatus | null =>
  modelsDevCatalogStatus;

export const getModelsDevCatalogModels = (): readonly CatalogPresetModel[] =>
  MODELS_DEV_CATALOG_MODELS;

/**
 * Replace the in-memory models.dev catalog.
 *
 * Empty or invalid payloads are ignored so previously loaded catalog data is
 * never wiped out by a failed/partial response.
 */
export const updateModelsDevCatalog = (
  payload: ModelsDevCatalogPayload | null | undefined,
) => {
  if (!payload || typeof payload !== 'object') {
    return;
  }
  if (!payload.status || typeof payload.status !== 'object') {
    return;
  }
  if (!Array.isArray(payload.models) || payload.models.length === 0) {
    return;
  }
  const validModels = payload.models.filter(isValidCatalogModel);
  if (validModels.length === 0) {
    return;
  }

  MODELS_DEV_CATALOG_MODELS.length = 0;
  MODELS_DEV_CATALOG_MODELS.push(...validModels);

  modelsDevCatalogById.clear();
  for (const model of MODELS_DEV_CATALOG_MODELS) {
    const key = normalizePresetModelId(model.id);
    const bucket = modelsDevCatalogById.get(key);
    if (bucket) {
      bucket.push(model);
    } else {
      modelsDevCatalogById.set(key, [model]);
    }
  }
  modelsDevCatalogStatus = payload.status;
  notifyPresetModelsUpdated();
};

const findCuratedPresetModelById = (
  normalizedModelId: string,
  preferredNpm?: string,
): PresetModel | undefined => {
  const findInModels = (models: PresetModel[] = []) =>
    models.find((presetModel) => normalizePresetModelId(presetModel.id) === normalizedModelId);

  if (preferredNpm) {
    const preferredMatch = findInModels(PRESET_MODELS[preferredNpm] || []);
    if (preferredMatch) {
      return preferredMatch;
    }
  }

  for (const [npmKey, models] of Object.entries(PRESET_MODELS)) {
    if (preferredNpm && npmKey === preferredNpm) {
      continue;
    }
    const matchedPresetModel = findInModels(models);
    if (matchedPresetModel) {
      return matchedPresetModel;
    }
  }

  return undefined;
};

/**
 * Find a preset model by exact model ID.
 *
 * Matching is provider-aware but not provider-limited:
 * 1. Prefer the current provider's npm group in the curated catalog first.
 * 2. Fall back to every curated preset group.
 * 3. Finally fall back to the models.dev catalog (preferred npm first).
 */
export const findPresetModelById = (
  modelId: string,
  preferredNpm?: string,
): PresetModel | undefined => {
  const normalizedModelId = normalizePresetModelId(modelId);
  if (!normalizedModelId) {
    return undefined;
  }

  const curatedMatch = findCuratedPresetModelById(normalizedModelId, preferredNpm);
  if (curatedMatch) {
    return curatedMatch;
  }

  const catalogMatches = modelsDevCatalogById.get(normalizedModelId);
  if (!catalogMatches || catalogMatches.length === 0) {
    return undefined;
  }
  if (preferredNpm) {
    const preferredCatalogMatch = catalogMatches.find((model) => model.npm === preferredNpm);
    if (preferredCatalogMatch) {
      return preferredCatalogMatch;
    }
  }
  return catalogMatches[0];
};

/**
 * Search the curated presets and the full models.dev catalog.
 *
 * Curated presets come first (preferred npm group first, deduped by lowercase
 * id), then catalog entries are appended with prefix matches before substring
 * matches. Results are capped at `limit`.
 */
export const searchCatalogPresetModels = (
  query: string,
  preferredNpm?: string,
  limit = 24,
): PresetModel[] => {
  const normalizedQuery = normalizeCatalogText(query);
  const maxResults = Number.isFinite(limit) ? Math.max(0, Math.floor(limit)) : 24;
  if (!normalizedQuery || maxResults === 0) {
    return [];
  }

  const results: PresetModel[] = [];
  const seenIds = new Set<string>();
  const pushUnique = (preset: PresetModel): boolean => {
    if (results.length >= maxResults) {
      return false;
    }
    const normalizedId = normalizePresetModelId(preset.id || '');
    if (!normalizedId || seenIds.has(normalizedId)) {
      return true;
    }
    seenIds.add(normalizedId);
    results.push(preset);
    return results.length < maxResults;
  };

  const matchesCuratedModel = (preset: PresetModel): boolean =>
    normalizePresetModelId(preset.id || '').includes(normalizedQuery)
    || normalizeCatalogText(preset.name).includes(normalizedQuery);

  const curatedGroups: PresetModel[][] = preferredNpm
    ? [
        PRESET_MODELS[preferredNpm] || [],
        ...Object.entries(PRESET_MODELS)
          .filter(([npmKey]) => npmKey !== preferredNpm)
          .map(([, models]) => models),
      ]
    : Object.values(PRESET_MODELS);

  let hasRoom = true;
  for (const group of curatedGroups) {
    for (const preset of group) {
      if (!preset || !matchesCuratedModel(preset)) {
        continue;
      }
      if (!pushUnique(preset)) {
        hasRoom = false;
        break;
      }
    }
    if (!hasRoom) {
      break;
    }
  }
  if (!hasRoom) {
    return results;
  }

  const prefixMatches: CatalogPresetModel[] = [];
  const substringMatches: CatalogPresetModel[] = [];
  for (const model of MODELS_DEV_CATALOG_MODELS) {
    const id = normalizePresetModelId(model.id);
    const name = normalizeCatalogText(model.name);
    const providerId = normalizeCatalogText(model.providerId);
    const matches = id.includes(normalizedQuery)
      || name.includes(normalizedQuery)
      || providerId.includes(normalizedQuery);
    if (!matches) {
      continue;
    }
    const isPrefixMatch = id.startsWith(normalizedQuery)
      || name.startsWith(normalizedQuery)
      || providerId.startsWith(normalizedQuery);
    if (isPrefixMatch) {
      prefixMatches.push(model);
    } else {
      substringMatches.push(model);
    }
  }

  const orderByPreferredNpm = (models: CatalogPresetModel[]): CatalogPresetModel[] => {
    if (!preferredNpm) {
      return models;
    }
    const preferred = models.filter((model) => model.npm === preferredNpm);
    if (preferred.length === 0) {
      return models;
    }
    return [...preferred, ...models.filter((model) => model.npm !== preferredNpm)];
  };

  for (const model of [...orderByPreferredNpm(prefixMatches), ...orderByPreferredNpm(substringMatches)]) {
    if (!pushUnique(model)) {
      break;
    }
  }
  return results;
};

/**
 * Replace the contents of PRESET_MODELS with `models`.
 * The object reference stays the same so existing imports remain valid.
 *
 * If `models` is empty or invalid the call is a no-op so that
 * existing data is never accidentally wiped out.
 */
export const updatePresetModels = (models: Record<string, PresetModel[]>) => {
  // Guard: never replace with empty / invalid data
  if (!models || typeof models !== 'object' || Object.keys(models).length === 0) {
    return;
  }
  // Remove old keys
  for (const key of Object.keys(PRESET_MODELS)) {
    delete PRESET_MODELS[key];
  }
  // Copy new keys
  Object.assign(PRESET_MODELS, models);
  notifyPresetModelsUpdated();
};
