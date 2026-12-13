import type {
  AdminLibraryCostSummary,
  AdminLibraryCostValue,
  AdminLibraryPageResponse,
  AdminLibraryWorkspaceSummary,
  CatalogLibraryResponse,
  RetrievalConfig,
  WebIngestPolicy,
} from '@/shared/api/generated'

export type AdminLibraryRow = {
  id: string
  slug: string
  displayName: string
  lifecycleState: string
  documentCount: number
  queuedJobCount: number
  includeDocumentHintInMcpAnswers: boolean
  workspace: AdminLibraryWorkspaceSummary
  readiness: {
    ready: boolean
    missingBindingPurposes: string[]
  }
  costSummary: AdminLibraryCostSummary | null
  /**
   * The canonical cost projection the grid reads; null is the real NULL bucket
   * for a blocked/mixed-currency or completely unpriced rollup.
   */
  costValue?: AdminLibraryCostValue | null
}

export type AdminLibrariesPage = {
  items: AdminLibraryRow[]
  totalCount: number
  facets: AdminLibraryPageResponse['facets']
  aggregateCostSummary: AdminLibraryCostSummary | null
}

export type LibrarySettingsDraft = {
  displayName: string
  slug: string
  description: string
  lifecycleState: 'active' | 'archived'
  extractionPrompt: string
  includeDocumentHintInMcpAnswers: boolean
  textSearchConfig: string
  webIngestPolicy: WebIngestPolicy
}

export function adaptAdminLibrariesPage(response: AdminLibraryPageResponse): AdminLibrariesPage {
  return {
    items: response.items.map((item) => ({
      id: item.id,
      slug: item.slug,
      displayName: item.displayName,
      lifecycleState: item.lifecycleState,
      documentCount: item.documentCount,
      queuedJobCount: item.queuedJobCount,
      includeDocumentHintInMcpAnswers: item.includeDocumentHintInMcpAnswers,
      workspace: item.workspace,
      readiness: {
        ready: item.ingestionReadiness.ready,
        missingBindingPurposes: item.ingestionReadiness.missingBindingPurposes,
      },
      costSummary: item.costSummary ?? null,
      costValue: item.costValue ?? null,
    })),
    totalCount: response.totalCount,
    facets: response.facets,
    aggregateCostSummary: response.aggregateCostSummary ?? null,
  }
}

export function adaptLibrarySettings(
  library: CatalogLibraryResponse,
  retrievalConfig: RetrievalConfig,
): LibrarySettingsDraft {
  const recognitionEngine = library.recognitionPolicy.rasterImageEngine
  if (recognitionEngine !== 'vision') {
    throw new Error(`Unsupported raster image recognition engine: ${recognitionEngine}`)
  }
  return {
    displayName: library.displayName,
    slug: library.slug,
    description: library.description ?? '',
    lifecycleState: library.lifecycleState === 'active' ? 'active' : 'archived',
    extractionPrompt: library.extractionPrompt ?? '',
    includeDocumentHintInMcpAnswers: library.includeDocumentHintInMcpAnswers,
    textSearchConfig: retrievalConfig.lexical.textSearchConfig,
    webIngestPolicy: library.webIngestPolicy,
  }
}
