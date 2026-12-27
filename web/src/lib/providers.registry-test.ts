// Test-only provider catalog: what GET /api/providers/catalog answers. The Rust test
// `the_dashboard_tests_use_the_served_catalog` keeps the file equal to the registry.
import catalog from './provider-catalog.fixture.json'
import type { ProviderCatalogItem } from './providers'

// TypeScript reads the JSON's enum fields as plain strings, so the shape cannot be inferred.
const sections = catalog.sections as unknown as { providers: ProviderCatalogItem[] }[]

export const registryItems = sections.flatMap((section) => section.providers)
