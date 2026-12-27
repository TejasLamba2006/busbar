import { getProviderConnectionById } from "@/models";

/** The token of a FreePi connection, or null. */
export async function getFreepiToken(connectionId) {
  const connection = connectionId ? await getProviderConnectionById(connectionId) : null;
  if (connection?.provider !== "freepi") return null;
  return connection.accessToken || connection.apiKey || null;
}
