export function retainOnFailure<T>(result: PromiseSettledResult<T>, current: T): T {
  return result.status === 'fulfilled' ? result.value : current
}
