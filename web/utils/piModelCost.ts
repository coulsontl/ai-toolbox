/**
 * Shared `models[].cost` normalization for Pi-family config schemas.
 *
 * Pi, OmO Native, Oh My Pi and OpenClaw validate `models[].cost` strictly:
 * once the `cost` object exists, `input` / `output` / `cacheRead` /
 * `cacheWrite` are all required. A missing rate (common in models.dev, where
 * many models omit `cache_write`) makes the whole config fail validation.
 *
 * Only `models[].cost` is handled here. Override maps such as
 * `modelOverrides.<id>.cost` intentionally allow partial overrides and must
 * stay untouched.
 */

const isPlainRecord = (value: unknown): value is Record<string, unknown> => (
  typeof value === 'object' && value !== null && !Array.isArray(value)
);

const asFiniteNumber = (value: unknown): number | undefined => (
  typeof value === 'number' && Number.isFinite(value) ? value : undefined
);

const BASE_COST_KEYS = new Set([
  'input',
  'output',
  'cacheRead',
  'cacheWrite',
  'cache_read',
  'cache_write',
]);

/**
 * Normalize one model's `cost` field.
 *
 * - A non-object `cost` (null / scalar / array) yields `undefined`.
 * - `cache_read` / `cache_write` aliases fold into `cacheRead` / `cacheWrite`
 *   (camelCase wins when both are present) and are dropped.
 * - When none of the four rates is a finite number, returns `undefined`.
 * - Otherwise all four camelCase rates are written, missing ones as `0`;
 *   extension fields inside `cost` are preserved.
 */
export const normalizePiModelCost = (rawCost: unknown): Record<string, unknown> | undefined => {
  if (!isPlainRecord(rawCost)) {
    return undefined;
  }
  const input = asFiniteNumber(rawCost.input);
  const output = asFiniteNumber(rawCost.output);
  const cacheRead = asFiniteNumber(rawCost.cacheRead) ?? asFiniteNumber(rawCost.cache_read);
  const cacheWrite = asFiniteNumber(rawCost.cacheWrite) ?? asFiniteNumber(rawCost.cache_write);
  if (
    input === undefined
    && output === undefined
    && cacheRead === undefined
    && cacheWrite === undefined
  ) {
    return undefined;
  }

  const normalized: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(rawCost)) {
    if (!BASE_COST_KEYS.has(key)) {
      normalized[key] = value;
    }
  }
  normalized.input = input ?? 0;
  normalized.output = output ?? 0;
  normalized.cacheRead = cacheRead ?? 0;
  normalized.cacheWrite = cacheWrite ?? 0;
  return normalized;
};

export interface PiModelCostFormValues {
  costInput?: number;
  costOutput?: number;
  costCacheRead?: number;
  costCacheWrite?: number;
}

/**
 * Read the four cost form inputs from a stored `cost` object.
 *
 * `cache_read` / `cache_write` aliases fold into the camelCase fields so that
 * opening and re-saving a hand-written or imported model preserves its cache
 * rates instead of zeroing them. Missing / non-finite values stay `undefined`.
 */
export const readPiModelCostFormValues = (rawCost: unknown): PiModelCostFormValues => {
  if (!isPlainRecord(rawCost)) {
    return {};
  }
  return {
    costInput: asFiniteNumber(rawCost.input),
    costOutput: asFiniteNumber(rawCost.output),
    costCacheRead: asFiniteNumber(rawCost.cacheRead) ?? asFiniteNumber(rawCost.cache_read),
    costCacheWrite: asFiniteNumber(rawCost.cacheWrite) ?? asFiniteNumber(rawCost.cache_write),
  };
};

/**
 * Build a complete `cost` object from the model form's four cost inputs.
 *
 * Extension fields already present on `existingCost` are preserved. Returns
 * `undefined` (delete `cost`) when all four form fields are empty; otherwise
 * fills unset rates with `0`.
 */
export const buildPiModelCostFromFormValues = (
  existingCost: unknown,
  values: PiModelCostFormValues,
): Record<string, unknown> | undefined => {
  const input = asFiniteNumber(values.costInput);
  const output = asFiniteNumber(values.costOutput);
  const cacheRead = asFiniteNumber(values.costCacheRead);
  const cacheWrite = asFiniteNumber(values.costCacheWrite);
  if (
    input === undefined
    && output === undefined
    && cacheRead === undefined
    && cacheWrite === undefined
  ) {
    return undefined;
  }

  const nextCost: Record<string, unknown> = {};
  if (isPlainRecord(existingCost)) {
    for (const [key, value] of Object.entries(existingCost)) {
      if (!BASE_COST_KEYS.has(key)) {
        nextCost[key] = value;
      }
    }
  }
  nextCost.input = input ?? 0;
  nextCost.output = output ?? 0;
  nextCost.cacheRead = cacheRead ?? 0;
  nextCost.cacheWrite = cacheWrite ?? 0;
  return nextCost;
};
