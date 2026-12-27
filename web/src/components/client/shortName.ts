/** A client's connection name without the `Client: <email> - ` the owner's lists need. */
export const shortName = (c: { name: string | null; provider: string }) =>
  c.name?.replace(/^Client: .*? - /, '') || c.provider
