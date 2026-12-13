import type { AdminLibraryPageResponse, CatalogLibraryResponse } from '@/shared/api/generated'
import i18n from '@/shared/i18n'
import { formatCost, formatUnpricedCalls } from '@/shared/format'
import { ruleText, validateWebRules } from '@/shared/lib/webIngestPatterns'
import { adaptAdminLibrariesPage, adaptLibrarySettings } from './librariesAdapter'

const library: CatalogLibraryResponse = {
  id: 'lib-1',
  workspaceId: 'ws-1',
  slug: 'manuals',
  displayName: 'Manuals',
  description: null,
  extractionPrompt: null,
  includeDocumentHintInMcpAnswers: true,
  lifecycleState: 'active',
  ingestionReadiness: { ready: true, missingBindingPurposes: [] },
  runtimeReadiness: { missingBindingPurposes: [] },
  recognitionPolicy: { rasterImageEngine: 'vision' },
  retrievalConfig: { lexical: { textSearchConfig: 'english' } },
  webIngestPolicy: {
    crawlFilter: {
      allowPatterns: [{ kind: 'url_prefix', value: 'https://docs.example.test', source: 'import' }],
      blockPatterns: [],
    },
    materializationFilter: { allowPatterns: [], blockPatterns: [] },
  },
}

describe('libraries adapter', () => {
  it('refuses Xberg instead of silently converting a stale server policy', () => {
    const xbergLibrary: CatalogLibraryResponse = {
      ...library,
      recognitionPolicy: { rasterImageEngine: 'xberg' },
    } as unknown as CatalogLibraryResponse
    expect(() => adaptLibrarySettings(xbergLibrary, library.retrievalConfig)).toThrow(
      'Unsupported raster image recognition engine: xberg',
    )
  })

  it('refuses a native raster engine instead of silently replacing the policy', () => {
    const nativeLibrary: CatalogLibraryResponse = {
      ...library,
      recognitionPolicy: { rasterImageEngine: 'native' },
    } as unknown as CatalogLibraryResponse
    expect(() => adaptLibrarySettings(nativeLibrary, library.retrievalConfig)).toThrow(
      'Unsupported raster image recognition engine: native',
    )
  })

  it('maps list rows without inventing absent costs', () => {
    const response: AdminLibraryPageResponse = {
      items: [
        {
          id: 'lib-1',
          slug: 'manuals',
          displayName: 'Manuals',
          lifecycleState: 'active',
          includeDocumentHintInMcpAnswers: true,
          documentCount: 17,
          queuedJobCount: 9,
          ingestionReadiness: { ready: true, missingBindingPurposes: [] },
          workspace: { id: 'ws-1', slug: 'main', displayName: 'Main' },
        },
      ],
      totalCount: 1,
      facets: { activeCount: 1, readyCount: 1, workspaceCount: 1 },
    }

    expect(adaptAdminLibrariesPage(response).items[0]).toMatchObject({
      costSummary: null,
      documentCount: 17,
      queuedJobCount: 9,
    })
  })

  it('formats partial and unknown coverage explicitly', () => {
    expect(
      formatCost(
        {
          costRollupFreshness: 'current',
          costCoverage: 'partial',
          currencyCode: 'USD',
          providerCallCount: 4,
          totalCost: '1.25',
          unpricedProviderCallCount: 3,
        },
        'Cost unknown',
        (count) => formatUnpricedCalls(count, i18n.getFixedT('en'), 'en'),
        'en',
      ),
    ).toContain('3 unpriced calls')
    expect(
      formatCost(
        null,
        'Cost unknown',
        (count) => formatUnpricedCalls(count, i18n.getFixedT('en'), 'en'),
        'en',
      ),
    ).toBe('Cost unknown')
  })

  it('adapts settings and preserves pattern provenance on an unchanged rule', () => {
    const draft = adaptLibrarySettings(library, library.retrievalConfig)
    const policy = draft.webIngestPolicy
    const { rules } = validateWebRules(ruleText(policy), policy, true)

    expect(draft).not.toHaveProperty('recognitionEngine')
    expect(draft).not.toHaveProperty('chunkingTemplate')
    expect(rules?.crawlFilter.allowPatterns[0]?.source).toBe('import')
  })

  it('rejects unsupported pattern kinds', () => {
    const policy = library.webIngestPolicy
    const { rules, errors } = validateWebRules(
      { ...ruleText(policy), crawlAllow: 'regex:^/private' },
      policy,
      true,
    )
    expect(rules).toBeNull()
    expect(errors.crawlAllow).toMatchObject({ code: 'kind', line: 1 })
  })
})
