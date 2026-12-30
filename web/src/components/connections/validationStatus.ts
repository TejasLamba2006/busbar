export type ValidationResult = 'active' | 'unknown' | 'invalid'

export function connectionValidationStatus(
  result: { supported?: boolean; valid?: boolean; error?: string | null },
  compatible: boolean
): ValidationResult {
  if (compatible && result.error === 'No model available for validation') return 'unknown'
  if (!result.supported) return 'unknown'
  return result.valid ? 'active' : 'invalid'
}

export function compatibleModelAllowed(model: string, strict: boolean): boolean {
  return !strict || Boolean(model.trim())
}

export function savedTestStatus(result: ValidationResult): 'active' | 'unknown' {
  return result === 'active' ? 'active' : 'unknown'
}

export function canBulkAddCompatible(model: string, strict: boolean, count: number): boolean {
  return count === 0 || compatibleModelAllowed(model, strict)
}
