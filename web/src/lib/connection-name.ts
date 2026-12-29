export function generateConnectionName(
  existingNames: string[] = [],
  randomSuffix: () => string = () => crypto.randomUUID()
): string {
  const used = new Set(existingNames.map((name) => name.trim().toLowerCase()).filter(Boolean))
  const suffix = randomSuffix().trim() || crypto.randomUUID()
  const baseName = `Connection ${suffix}`
  let name = baseName
  let index = 2
  while (used.has(name.toLowerCase())) {
    name = `${baseName} ${index++}`
  }
  return name
}
