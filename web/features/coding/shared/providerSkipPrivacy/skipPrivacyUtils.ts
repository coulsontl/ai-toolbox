/**
 * Provider-level "skip privacy redaction" meta read/merge helpers.
 *
 * Mirrors the billing / custom-header subset pattern: the gateway reads
 * `meta.skipPrivacy` for the provider that actually serves a request (the
 * Rust adapter also accepts `skip_privacy`). This module only owns that one
 * key, so it can be chained as the outermost merge in a form's `meta:`
 * builder without touching unrelated metadata.
 */

/** Persisted key written by the frontend; the Rust adapter also reads `skip_privacy`. */
const SKIP_PRIVACY_META_KEY = 'skipPrivacy';

/**
 * Whether a provider meta opts out of privacy redaction.
 *
 * Only a literal `true` counts; absent, non-boolean and non-object metadata
 * all mean "redact as usual", so old providers keep their behavior.
 */
export function getSkipPrivacyFromMeta(meta: unknown): boolean {
  if (meta === null || typeof meta !== 'object' || Array.isArray(meta)) {
    return false;
  }
  return (meta as Record<string, unknown>)[SKIP_PRIVACY_META_KEY] === true;
}

/**
 * Copy `meta` and set or remove the skip-privacy key.
 *
 * Disabling removes the key instead of writing `skipPrivacy: false`, keeping
 * the stored record shape identical to one that never had the option. The
 * input object is never mutated.
 */
export function mergeSkipPrivacyIntoMeta<T extends object | undefined>(
  meta: T,
  enabled: boolean,
): T {
  if (meta === undefined && !enabled) {
    return meta;
  }

  const nextMeta = { ...(meta ?? {}) } as Record<string, unknown>;
  if (enabled) {
    nextMeta[SKIP_PRIVACY_META_KEY] = true;
  } else {
    delete nextMeta[SKIP_PRIVACY_META_KEY];
  }
  return nextMeta as T;
}
