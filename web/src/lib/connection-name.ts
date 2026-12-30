export function singleConnectionName(
  existingNames: string[],
  createId: () => string = () => crypto.randomUUID()
): string {
  const taken = new Set(existingNames.map((name) => name.trim().toLowerCase()).filter(Boolean))
  const base = `Connection ${createId()}`
  if (!taken.has(base.toLowerCase())) return base

  let suffix = 2
  while (taken.has(`${base} (${suffix})`.toLowerCase())) suffix += 1
  return `${base} (${suffix})`
}
