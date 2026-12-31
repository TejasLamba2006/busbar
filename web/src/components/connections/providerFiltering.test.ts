import { describe, expect, test } from 'bun:test'

import {
  CATEGORY_FILTERS,
  buildFilterSearch,
  buildModelIndex,
  findModelMatches,
  getProviderCategories,
  getSectionId,
  isConfigured,
  matchesCategory,
  matchesMedia,
  matchesProviderSearch,
  normalizeCategory,
  normalizeDisplayMode,
  normalizeMedia,
  readFilterParams,
  getServiceKinds,
  SECTION_TITLES,
  SECTION_ORDER,
  type ProviderGroup,
} from './providerFiltering'
import { registryItems } from '../../lib/providers.registry-test'

describe("matchesProviderSearch", () => {
  const info = { name: "OpenRouter", alias: "or", aliases: ["open-router"] };
  test("matches name, id, alias and aliases; empty matches all", () => {
    expect(matchesProviderSearch("openrouter", info, "")).toBe(true);
    expect(matchesProviderSearch("openrouter", info, "ROUTER")).toBe(true);
    expect(matchesProviderSearch("x-key", { name: "Foo" }, "x-k")).toBe(true);
    expect(matchesProviderSearch("openrouter", info, "or")).toBe(true);
    expect(matchesProviderSearch("zzz", { name: "Foo", alias: "pref" }, "pref")).toBe(true);
    expect(matchesProviderSearch("zzz", info, "open-r")).toBe(true);
    expect(matchesProviderSearch("zzz", { name: "Foo" }, "nope")).toBe(false);
  });
});

describe("categories", () => {
  test("lists 14 chips with All first", () => {
    expect(CATEGORY_FILTERS).toHaveLength(14);
    expect(CATEGORY_FILTERS[0].id).toBe("all");
  });
  test("classifies by group, id sets and service kinds", () => {
    expect(getProviderCategories("cursor", {}, "oauth")).toEqual(new Set(["oauth", "ide"]));
    expect(getProviderCategories("openrouter", {}, "apikey")).toEqual(new Set(["apikey", "aggregators"]));
    expect(getProviderCategories("opencode", { noAuth: true }, "free")).toEqual(new Set(["free", "noauth"]));
    expect(getProviderCategories("x", { hasFree: true }, "apikey").has("free")).toBe(true);
    expect(getProviderCategories("ollama-local", {}, "apikey").has("local")).toBe(true);
    expect(getProviderCategories("n", {}, "custom").has("custom")).toBe(true);
    expect(getProviderCategories("c", {}, "webCookie").has("webcookie")).toBe(true);
    const media = getProviderCategories("m", { serviceKinds: ["tts", "webSearch"], fetchConfig: {} }, "apikey");
    expect(media.has("audio") && media.has("search") && media.has("fetch")).toBe(true);
  });
  test("a served tier decides free and promo", () => {
    expect(getProviderCategories("groq", { tier: "free" }, "apikey").has("free")).toBe(true);
    const promo = getProviderCategories("x", { tier: "promo", hasFree: true }, "apikey");
    expect([promo.has("promo"), promo.has("free")]).toEqual([true, false]);
  });
  test("matchesCategory treats all/empty as pass-through", () => {
    const cats = new Set(["oauth"]);
    expect(matchesCategory(cats, "all")).toBe(true);
    expect(matchesCategory(cats, "oauth")).toBe(true);
    expect(matchesCategory(cats, "ide")).toBe(false);
  });
});

describe("media + sections", () => {
  test("llm is the default kind; config objects count for search/fetch", () => {
    expect(matchesMedia({}, "image")).toBe(false);
    expect(matchesMedia({ serviceKinds: ["image"] }, "image")).toBe(true);
    expect(matchesMedia({ searchConfig: {} }, "webSearch")).toBe(true);
    expect(matchesMedia({}, "")).toBe(true);
  });
  test("routes non-llm providers to dedicated sections instead of hiding them", () => {
    expect(getSectionId({ serviceKinds: ["webSearch"] }, "apikey", "a")).toBe("search");
    expect(getSectionId({ serviceKinds: ["tts"] }, "apikey", "a")).toBe("audio");
    expect(getSectionId({ serviceKinds: ["image"] }, "apikey", "a")).toBe("image");
    expect(getSectionId({ serviceKinds: ["embedding"] }, "apikey", "a")).toBe("embedding");
    expect(getSectionId({}, "apikey", "comfyui")).toBe("local");
    expect(getSectionId({}, "freeTier", "a")).toBe("free");
    expect(getSectionId({}, "apikey", "a")).toBe("apikey");
    expect(getSectionId({}, "oauth", "a")).toBe("oauth");
  });
  test('routes promo providers before existing sections, but keeps custom first', () => {
    expect(getSectionId({ tier: 'promo' }, 'apikey', 'a')).toBe('promo')
    expect(getSectionId({ tier: 'promo' }, 'oauth', 'a')).toBe('promo')
    expect(getSectionId({ tier: 'promo', serviceKinds: ['tts'] }, 'apikey', 'a')).toBe('promo')
    expect(getSectionId({ tier: 'promo' }, 'apikey', 'comfyui')).toBe('promo')
    expect(getSectionId({ tier: 'promo' }, 'custom', 'custom-1')).toBe('custom')
    expect(getSectionId({ tier: 'standard' }, 'oauth', 'a')).toBe('oauth')
  });
  test('places Promo Providers between custom and sign-in sections', () => {
    expect(SECTION_TITLES.promo).toBe('Promo Providers')
    expect(SECTION_ORDER).toEqual([
      'custom', 'promo', 'oauth', 'free', 'apikey', 'search', 'audio', 'image', 'embedding', 'local',
    ])
  });
  test("isConfigured counts connections or noAuth", () => {
    expect(isConfigured({ total: 1 }, {})).toBe(true);
    expect(isConfigured({ total: 0 }, { noAuth: true })).toBe(true);
    expect(isConfigured({ total: 0 }, {})).toBe(false);
  });
});

describe("model search", () => {
  const index = buildModelIndex({
    staticModels: { cc: [{ id: "claude-sonnet-5", name: "Claude Sonnet 5" }] },
    liveIds: ["cc/claude-haiku-5", "gh/gpt-5", "combo-no-slash"],
    custom: [{ providerAlias: "gh", id: "my-gpt-tune", name: "Tuned" }],
  });
  test("merges static, live and custom sources", () => {
    expect(findModelMatches(index, ["cc"], "claude").count).toBe(2);
    expect(findModelMatches(index, ["gh"], "gpt").samples).toEqual(["gpt-5", "my-gpt-tune"]);
  });
  test("matches by model name and dedupes across alias/id keys", () => {
    expect(findModelMatches(index, ["cc", "cc"], "SONNET").count).toBe(1);
    expect(findModelMatches(index, ["gh"], "tuned").count).toBe(1);
  });
  test("returns nothing for empty query or unknown provider", () => {
    expect(findModelMatches(index, ["cc"], "").count).toBe(0);
    expect(findModelMatches(index, ["zz"], "claude").count).toBe(0);
  });
  test("caps samples", () => {
    expect(findModelMatches(index, ["cc", "gh"], "-", 2).samples).toHaveLength(2);
  });
});

describe("URL / display mode sync", () => {
  test("normalizes invalid values", () => {
    expect(normalizeDisplayMode("bogus")).toBe("all");
    expect(normalizeDisplayMode("compact")).toBe("compact");
    expect(normalizeCategory("nope")).toBe("all");
    expect(normalizeMedia("nope")).toBe("");
    expect(normalizeMedia("webFetch")).toBe("webFetch");
  });
  test("reads params", () => {
    expect(readFilterParams("?search=gpt&model=claude&mode=compact&cat=ide&media=tts")).toEqual({
      search: "gpt", model: "claude", mode: "compact", cat: "ide", media: "tts",
    });
    expect(readFilterParams("").mode).toBeNull();
  });
  test("builds a minimal query string and round-trips", () => {
    expect(buildFilterSearch({ search: "", model: "", mode: "all", cat: "all", media: "" })).toBe("");
    const s = buildFilterSearch({ search: " gpt ", model: "claude", mode: "configured", cat: "free", media: "image" });
    expect(s).toBe("?search=gpt&model=claude&mode=configured&cat=free&media=image");
    expect(readFilterParams(s)).toMatchObject({ search: "gpt", model: "claude", mode: "configured", cat: "free", media: "image" });
  });
});

describe('served catalog', () => {
  test('every provider has a section that renders, and media-only ones leave the chat sections', () => {
    for (const p of registryItems) {
      const group = p.category as ProviderGroup
      const section = getSectionId(p, group, p.id)
      expect(SECTION_ORDER).toContain(section)
      if (group !== 'oauth' && !getServiceKinds(p).includes('llm')) expect(['apikey', 'free']).not.toContain(section)
    }
  })
  test('shows providers with active promo tiers in the promo section', () => {
    const promoEntries = registryItems.filter((p) => {
      const group = p.category as ProviderGroup
      return getSectionId(p, group, p.id) === 'promo'
    })
    expect(promoEntries.map((provider) => provider.id).sort()).toEqual([
      'adaptionlabs',
      'agentastic',
      'bypassed',
      'free-pi',
      'jarvislabs',
      'wellflow',
      'workbuddy',
    ])
  })
})
