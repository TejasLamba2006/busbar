import type { RequestDetail } from './types'

/** Credential-named members and key-shaped strings never reach a copied command. */
const SECRET_KEY = /^(api[-_]?key|x-api-key|authorization|access[-_]?token|refresh[-_]?token|client[-_]?secret|cookie)$/i
const SECRET_TEXT = /\b(sk|rk)-[A-Za-z0-9_-]{16,}|\bBearer\s+[A-Za-z0-9._~+/-]{16,}=*/g

function scrub(key: string, value: unknown): unknown {
  if (SECRET_KEY.test(key) && typeof value === 'string') return '[REDACTED]'
  return typeof value === 'string' ? value.replace(SECRET_TEXT, '[REDACTED]') : value
}

/** A copy-pasteable curl for a stored request; the key is always the `$BUSBAR_API_KEY` placeholder. */
export function buildCurlSnippet(detail: RequestDetail, origin: string): string {
  const endpoint = detail.endpoint || (detail.request?.questions ? '/v1/decisions' : '/v1/chat/completions')
  const model = detail.provider ? `${detail.provider}/${detail.model}` : detail.model
  const sent = detail.providerRequest
  const asked = detail.request
  let payload: unknown = {}
  if (sent && (sent.messages || sent.input || sent.prompt || sent.questions)) {
    payload = sent
  } else if (asked?.messages) {
    const { messages, temperature, max_tokens, stream } = asked
    payload = { model, messages, temperature, max_tokens, stream }
  } else if (asked && typeof asked === 'object') {
    payload = { model, ...asked }
  }
  const body = JSON.stringify(payload, scrub).replace(/'/g, "'\\''")
  return `curl ${origin}${endpoint} \\\n  -H "Authorization: Bearer $BUSBAR_API_KEY" \\\n  -H "Content-Type: application/json" \\\n  -d '${body}'`
}
