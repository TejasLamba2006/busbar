const AUTH_MODES = ['password', 'oidc', 'saml', 'sso', 'both'] as const

/** `sso` and `both` come from version 1 installs; `ssoType` names their protocol. */
export type AuthMode = (typeof AUTH_MODES)[number]

export function toAuthMode(stored: string | undefined): AuthMode {
  return AUTH_MODES.find((mode) => mode === stored) ?? 'password'
}

export function toSsoType(ssoType: string | undefined, authMode: string | undefined): 'oidc' | 'saml' {
  return ssoType === 'saml' || (!ssoType && authMode === 'saml') ? 'saml' : 'oidc'
}

// OIDC client-secret handling for the SSO settings form (issue #1749).
//
// The server strips `oidcClientSecret` from GET /api/settings responses, so
// the form can never pre-fill it — and a blank field must mean "keep the
// stored secret", not "clear it". The form therefore sends the secret only
// when the operator typed a new value; the backend drops a blank secret the
// same way (see HandleUpdateSettings), so either layer alone preserves it.

/** The settings-payload fragment for a typed OIDC client secret: the secret when non-blank, nothing when blank. */
export function oidcClientSecretUpdate(secret: string): Record<string, string> {
  const value = secret.trim()
  if (value === '') return {}
  return { oidcClientSecret: value }
}
