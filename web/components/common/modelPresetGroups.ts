import type { PresetModel } from '../../constants/presetModels.ts';

export interface ModelPresetGroupsResult {
  primaryPresets: PresetModel[];
  otherPresets: PresetModel[];
  preferredNpm: string | undefined;
  hasAny: boolean;
}

const normalizePrimaryNpmTypes = (
  primaryNpmTypes?: string | readonly string[],
): string[] => {
  const rawTypes = typeof primaryNpmTypes === 'string'
    ? [primaryNpmTypes]
    : primaryNpmTypes ?? [];
  const normalized: string[] = [];
  const seen = new Set<string>();
  for (const rawType of rawTypes) {
    const npmType = rawType?.trim();
    if (!npmType || seen.has(npmType)) {
      continue;
    }
    seen.add(npmType);
    normalized.push(npmType);
  }
  return normalized;
};

/**
 * Split the preset catalog into a primary protocol group and an "other" group.
 *
 * Presets are deduped globally by trimmed `id` (empty ids are skipped). When no
 * primary npm type is given, or none of the primary groups yields a preset, the
 * whole deduped catalog falls back to `primaryPresets` so the picker is never
 * left empty on an unknown SDK type.
 */
export function buildModelPresetGroups(
  presetModelsByNpm: Record<string, PresetModel[]>,
  primaryNpmTypes?: string | readonly string[],
): ModelPresetGroupsResult {
  const normalizedPrimary = normalizePrimaryNpmTypes(primaryNpmTypes);
  const preferredNpm = normalizedPrimary[0];

  const primaryPresets: PresetModel[] = [];
  const otherPresets: PresetModel[] = [];
  const seenPresetIds = new Set<string>();

  const pushUnique = (target: PresetModel[], preset: PresetModel | undefined) => {
    const id = preset?.id?.trim();
    if (!preset || !id || seenPresetIds.has(id)) {
      return;
    }
    seenPresetIds.add(id);
    target.push(preset);
  };

  for (const npmType of normalizedPrimary) {
    for (const preset of presetModelsByNpm[npmType] ?? []) {
      pushUnique(primaryPresets, preset);
    }
  }

  // Fallback: no primary group matched (or no primary type declared) — show
  // every deduped preset under the primary heading instead of an empty picker.
  if (primaryPresets.length === 0) {
    for (const models of Object.values(presetModelsByNpm)) {
      for (const preset of models ?? []) {
        pushUnique(primaryPresets, preset);
      }
    }
    return {
      primaryPresets,
      otherPresets,
      preferredNpm,
      hasAny: primaryPresets.length > 0,
    };
  }

  const primaryNpmSet = new Set(normalizedPrimary);
  for (const [npmType, models] of Object.entries(presetModelsByNpm)) {
    if (primaryNpmSet.has(npmType)) {
      continue;
    }
    for (const preset of models ?? []) {
      pushUnique(otherPresets, preset);
    }
  }

  return {
    primaryPresets,
    otherPresets,
    preferredNpm,
    hasAny: primaryPresets.length > 0 || otherPresets.length > 0,
  };
}
