import i18n from '@/shared/i18n'
import type {
  AiBindingPurpose,
  CatalogLibraryResponse,
  LibrarySummary,
} from '@/shared/api/generated'
import type { Library, Locale } from '@/shared/types'

const QUERY_READY_PURPOSES = new Set<AiBindingPurpose>([
  'embed_chunk',
  'query_compile',
  'query_answer',
  'agent',
])

export function isQueryPurpose(purpose: AiBindingPurpose) {
  return QUERY_READY_PURPOSES.has(purpose)
}

export function libraryBindingsPath(libraryId: string) {
  return `/admin/ai?scope=library&lib=${encodeURIComponent(libraryId)}`
}

function localizedLibraryName(slug: string, fallbackName: string, locale: Locale): string {
  return slug === 'default-library'
    ? i18n.t('shell.defaultLibraryLabel', { lng: locale })
    : fallbackName
}

export function mapShellLibrary(library: LibrarySummary, locale: Locale): Library {
  const missingBindingPurposes = library.missingBindingPurposes
  return {
    id: library.id,
    workspaceId: library.workspaceId,
    name: localizedLibraryName(library.slug, library.name, locale),
    createdAt: '',
    includeDocumentHintInMcpAnswers: true,
    ingestionReady: library.ingestionReady,
    queryReady: library.queryReady ?? !missingBindingPurposes.some(isQueryPurpose),
    missingBindingPurposes,
  }
}

export function mapCatalogLibrary(library: CatalogLibraryResponse, locale: Locale): Library {
  const missingBindingPurposes = library.runtimeReadiness.missingBindingPurposes
  return {
    id: library.id,
    workspaceId: library.workspaceId,
    name: localizedLibraryName(library.slug, library.displayName, locale),
    createdAt: '',
    includeDocumentHintInMcpAnswers: library.includeDocumentHintInMcpAnswers,
    ingestionReady: library.ingestionReadiness.ready,
    queryReady: !missingBindingPurposes.some(isQueryPurpose),
    missingBindingPurposes,
  }
}
