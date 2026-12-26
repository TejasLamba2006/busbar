import { NextResponse } from "next/server";
import { getProviderNodes } from "@/models";
import { ALIAS_TO_PROVIDER_ID } from "open-sse/services/model.js";
import { LOCAL_PROVIDER_ALIASES } from "@/sse/services/model.js";

// Every built-in id and alias, lower-cased, to its provider id.
const RESERVED = new Map(
  Object.entries({ ...ALIAS_TO_PROVIDER_ID, ...LOCAL_PROVIDER_ALIASES })
    .map(([name, id]) => [name.toLowerCase(), id]),
);

async function findConflict(key, excludeId) {
  const owner = RESERVED.get(key);
  if (owner) return `${owner.toLowerCase() === key ? "provider" : "provider alias"} "${key}"`;
  const node = (await getProviderNodes())
    .find((n) => n.id !== excludeId && n.prefix?.trim().toLowerCase() === key);
  return node ? `provider node "${node.name?.trim() ? node.name : node.id}"` : "";
}

// 409 for a prefix that is already taken, null for a free one. `excludeId` is the node being edited.
export async function prefixConflictResponse(prefix, excludeId) {
  const typed = prefix.trim();
  const conflict = await findConflict(typed.toLowerCase(), excludeId);
  if (!conflict) return null;
  return NextResponse.json(
    {
      error: `Prefix "${typed}" is already used by ${conflict}. Choose a different prefix.`,
      code: "PREFIX_CONFLICT",
      prefix: typed,
      conflict,
    },
    { status: 409 },
  );
}
