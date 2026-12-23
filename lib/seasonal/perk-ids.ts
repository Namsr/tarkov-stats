export function seasonalPerkIds(value: unknown): string[] | undefined {
  if (!Array.isArray(value)) return undefined;
  const ids = new Set<string>();
  for (const id of value) {
    if (typeof id === "string" && /^[a-f0-9]{24}$/.test(id)) ids.add(id);
  }
  return value.length && ids.size === 0 ? undefined : [...ids];
}
