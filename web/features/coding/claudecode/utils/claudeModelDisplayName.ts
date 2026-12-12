/**
 * Resolve the display name a model mapping row should show for a picked model.
 *
 * The "request model" AutoComplete labels aliased models as `name (id)` but
 * stores the plain id as the picked value. Writing that raw id into the
 * "display name" input drops the alias the user just saw; matching the id back
 * against the same candidate list keeps it. The match is exact (case-sensitive
 * too): ids are opaque upstream keys, and a fuzzy match would silently attach
 * the wrong alias. A missing or blank name — or one identical to the id — falls
 * back to the id so the column never goes empty.
 */
export function resolveClaudeModelDisplayName(
  modelId: string,
  candidates: ReadonlyArray<{ id: string; name?: string }>,
): string {
  const candidate = candidates.find((entry) => entry.id === modelId);
  const candidateName = candidate?.name?.trim();

  if (!candidateName || candidateName === modelId) {
    return modelId;
  }

  return candidateName;
}
