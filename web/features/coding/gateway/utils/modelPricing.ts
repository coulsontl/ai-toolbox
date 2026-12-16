import type { ModelPricing, ModelPricingContextTier } from '@/services';
import { filterProviderItems } from '../../shared/providerList/sortProviders';

/**
 * Local search over the model pricing list. The backend returns the whole
 * price table at once, so filtering stays in the modal.
 *
 * Only `model_id` and `display_name` are searchable: the price fields are
 * strings like `"0"` or `"5"`, so including them would make a one-digit query
 * match nearly every row. Matching (trim, case-insensitive, empty keyword
 * returns the same array) comes from `filterProviderItems`.
 */
export const filterModelPricing = (pricingList: ModelPricing[], keyword: string) =>
  filterProviderItems(pricingList, keyword, (pricing) => [
    pricing.model_id,
    pricing.display_name,
  ]);

const NON_NEGATIVE_DECIMAL_PATTERN = /^\d+(?:\.\d+)?$/;

export const isNonNegativeDecimalString = (value: string) =>
  NON_NEGATIVE_DECIMAL_PATTERN.test(value.trim());

/**
 * Human-readable context threshold: `200000 -> ">200K"`, `1000000 -> ">1M"`,
 * `1500000 -> ">1.5M"`, `1050000 -> ">1.05M"`, `1500 -> ">1,500"`. Values
 * that are not whole 10K above 1M or whole K below 1M keep thousand separators
 * so the exact boundary stays visible.
 */
export const formatContextTierThreshold = (overTokens: number | string): string => {
  const rawText = typeof overTokens === 'string' ? overTokens.trim() : String(overTokens);
  const parsed = Number(rawText);
  if (!Number.isFinite(parsed)) {
    return `>${rawText}`;
  }
  const value = Math.trunc(parsed);
  if (value >= 1_000_000 && value % 10_000 === 0) {
    return `>${(value / 1_000_000).toFixed(2).replace(/\.?0+$/, '')}M`;
  }
  if (value >= 1_000 && value % 1_000 === 0) {
    return `>${value / 1_000}K`;
  }
  return `>${String(value).replace(/\B(?=(\d{3})+(?!\d))/g, ',')}`;
};

const parseNonNegativeDecimal = (
  rawValue: string,
  label: string,
): { digits: bigint; scale: number } => {
  const trimmedValue = rawValue.trim();
  if (!NON_NEGATIVE_DECIMAL_PATTERN.test(trimmedValue)) {
    throw new Error(`Invalid ${label}: ${rawValue}`);
  }
  const [integerPart, fractionPart = ''] = trimmedValue.split('.');
  return {
    digits: BigInt(`${integerPart}${fractionPart}`),
    scale: fractionPart.length,
  };
};

const formatScaledDecimal = (digits: bigint, scale: number): string => {
  if (digits === 0n) {
    return '0';
  }
  const digitText = digits.toString();
  if (scale === 0) {
    return digitText;
  }
  const paddedText = digitText.padStart(scale + 1, '0');
  const integerPart = paddedText.slice(0, -scale);
  const fractionPart = paddedText.slice(-scale).replace(/0+$/, '');
  return fractionPart ? `${integerPart}.${fractionPart}` : integerPart;
};

/**
 * Exact decimal multiplication of two non-negative decimal strings, done with
 * scaled integers so values like `0.1 * 3` never pick up IEEE-754 noise such
 * as `0.30000000000000004`. Trailing zeros in the fraction are trimmed.
 */
export const multiplyPriceString = (basePrice: string, multiplier: string): string => {
  const base = parseNonNegativeDecimal(basePrice, 'base price');
  const factor = parseNonNegativeDecimal(multiplier, 'multiplier');
  return formatScaledDecimal(base.digits * factor.digits, base.scale + factor.scale);
};

export type ModelPricingContextTierPriceField =
  | 'input_cost_per_million'
  | 'output_cost_per_million'
  | 'cache_read_cost_per_million'
  | 'cache_creation_cost_per_million';

export interface ModelPricingContextTierInput {
  over_tokens: number | string | null | undefined;
  input_cost_per_million?: string | null;
  output_cost_per_million?: string | null;
  cache_read_cost_per_million?: string | null;
  cache_creation_cost_per_million?: string | null;
}

export type ModelPricingContextTierErrorField =
  | 'over_tokens'
  | 'prices'
  | ModelPricingContextTierPriceField;

export type ModelPricingContextTierErrorCode =
  | 'invalid_threshold'
  | 'duplicate_threshold'
  | 'missing_price'
  | 'invalid_price';

export interface ModelPricingContextTierValidationError {
  /** Index in the input array, so form rows can highlight the right card. */
  index: number;
  field: ModelPricingContextTierErrorField;
  code: ModelPricingContextTierErrorCode;
}

export interface NormalizedModelPricingContextTiers {
  valid: boolean;
  tiers: ModelPricingContextTier[];
  errors: ModelPricingContextTierValidationError[];
}

const CONTEXT_TIER_PRICE_FIELDS: readonly ModelPricingContextTierPriceField[] = [
  'input_cost_per_million',
  'output_cost_per_million',
  'cache_read_cost_per_million',
  'cache_creation_cost_per_million',
];

const parsePositiveIntegerThreshold = (value: unknown): number | null => {
  if (typeof value === 'number') {
    return Number.isSafeInteger(value) && value > 0 ? value : null;
  }
  if (typeof value !== 'string') {
    return null;
  }
  const trimmedValue = value.trim();
  if (!/^\d+$/.test(trimmedValue)) {
    return null;
  }
  const parsed = Number(trimmedValue);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
};

/**
 * Clean and validate context tiers from form input:
 * - `over_tokens` must be a positive integer and unique within the model;
 * - every tier needs at least one non-negative decimal price (blank inherits);
 * - empty price fields are omitted instead of sent as empty strings;
 * - the result is sorted ascending by `over_tokens`.
 *
 * `errors` points at input indices, so callers can highlight the matching row.
 */
export const normalizeModelPricingContextTiers = (
  tiers: readonly ModelPricingContextTierInput[],
): NormalizedModelPricingContextTiers => {
  const errors: ModelPricingContextTierValidationError[] = [];
  const normalizedTiers: ModelPricingContextTier[] = [];
  const seenThresholds = new Set<number>();

  tiers.forEach((tier, index) => {
    const overTokens = parsePositiveIntegerThreshold(tier.over_tokens);
    let isDuplicateThreshold = false;
    if (overTokens == null) {
      errors.push({ index, field: 'over_tokens', code: 'invalid_threshold' });
    } else if (seenThresholds.has(overTokens)) {
      isDuplicateThreshold = true;
      errors.push({ index, field: 'over_tokens', code: 'duplicate_threshold' });
    } else {
      seenThresholds.add(overTokens);
    }

    const normalizedTier: ModelPricingContextTier = {
      over_tokens: overTokens ?? 0,
    };
    let hasProvidedPrice = false;
    for (const field of CONTEXT_TIER_PRICE_FIELDS) {
      const rawValue = tier[field];
      const trimmedValue = typeof rawValue === 'string' ? rawValue.trim() : '';
      if (!trimmedValue) {
        continue;
      }
      hasProvidedPrice = true;
      if (!NON_NEGATIVE_DECIMAL_PATTERN.test(trimmedValue)) {
        errors.push({ index, field, code: 'invalid_price' });
        continue;
      }
      normalizedTier[field] = trimmedValue;
    }
    if (!hasProvidedPrice) {
      errors.push({ index, field: 'prices', code: 'missing_price' });
    }

    if (overTokens != null && !isDuplicateThreshold) {
      normalizedTiers.push(normalizedTier);
    }
  });

  normalizedTiers.sort((leftTier, rightTier) => leftTier.over_tokens - rightTier.over_tokens);

  return {
    valid: errors.length === 0,
    tiers: normalizedTiers,
    errors,
  };
};

export interface EffectiveTierPriceBucket {
  value: string;
  inherited: boolean;
}

export interface EffectiveTierPricing {
  input: EffectiveTierPriceBucket;
  output: EffectiveTierPriceBucket;
  cacheRead: EffectiveTierPriceBucket;
  cacheCreation: EffectiveTierPriceBucket;
}

const resolveTierPriceBucket = (
  overrideValue: string | null | undefined,
  baseValue: string,
): EffectiveTierPriceBucket => {
  const trimmedOverride = typeof overrideValue === 'string' ? overrideValue.trim() : '';
  if (trimmedOverride) {
    return { value: trimmedOverride, inherited: false };
  }
  return { value: baseValue.trim(), inherited: true };
};

/**
 * Resolve the four billed unit prices for a context tier, inheriting any
 * omitted field from the model's base price and flagging which buckets came
 * from an override.
 */
export const resolveEffectiveTierPricing = (
  base: ModelPricing,
  tier: ModelPricingContextTier,
): EffectiveTierPricing => ({
  input: resolveTierPriceBucket(tier.input_cost_per_million, base.input_cost_per_million),
  output: resolveTierPriceBucket(tier.output_cost_per_million, base.output_cost_per_million),
  cacheRead: resolveTierPriceBucket(
    tier.cache_read_cost_per_million,
    base.cache_read_cost_per_million,
  ),
  cacheCreation: resolveTierPriceBucket(
    tier.cache_creation_cost_per_million,
    base.cache_creation_cost_per_million,
  ),
});
