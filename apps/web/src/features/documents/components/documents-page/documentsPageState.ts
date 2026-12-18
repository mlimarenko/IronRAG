import type { TFunction } from 'i18next'
import { useCallback, useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { Dispatch, SetStateAction } from 'react'

import {
  DEFAULT_TABLE_COLUMN_PREFERENCES,
  parseTableColumnPreferences,
  type TableColumnPreferences,
} from '@/components/ui'
import { getApiProblem } from '@/shared/api'
import type {
  DocumentListSortKey,
  DocumentListSortOrder,
  DocumentIndexingFilter,
  DocumentListStatusFilter,
} from '@/shared/api'
import {
  gridFacetKey,
  parseGridFilters,
  serializeGridFilters,
  type GridState,
} from '@/shared/data-grid'
import { useQueuedSearchParams } from '@/shared/hooks/useQueuedSearchParams'
import {
  isStorageRecord,
  parseNumberOption,
  parseTableSort,
  useTableState,
  type TableSortState,
} from '@/shared/hooks/useTableState'
import {
  DOCUMENT_GRID_COLUMNS,
  DOCUMENT_GRID_PREFERENCE_COLUMNS,
  documentFacetDecoders,
  documentsColumnFilters,
} from '@/features/documents/model/documentsGrid'

export const PAGE_SIZE_OPTIONS = [25, 50, 100, 200] as const
export type PageSizeOption = (typeof PAGE_SIZE_OPTIONS)[number]
const DEFAULT_PAGE_SIZE: PageSizeOption = 50

export const SEARCH_DEBOUNCE_MS = 300
export const SELECTED_DETAIL_REFRESH_MS = 5000
export const LIST_POLL_GRACE_MS = 60_000
export const LIST_POLL_INTERVAL_MS = 2500

export type DocumentsPageTab = 'documents' | 'web'
export const TERMINAL_RUN_STATES: ReadonlySet<string> = new Set([
  'completed',
  'completed_partial',
  'failed',
  'canceled',
])

const NOT_READY_STATUSES = [
  'processing',
  'queued',
  'paused',
  'pending_materialization',
  'failed',
  'canceled',
  'empty',
] as const satisfies readonly DocumentListStatusFilter[]

// Dashboard and operations links select the same lifecycle values as the column.
const LINK_STATUSES = {
  ready: ['ready'],
  notready: NOT_READY_STATUSES,
  inflight: ['processing', 'queued'],
  ...Object.fromEntries(NOT_READY_STATUSES.map((status) => [status, [status]])),
} as Readonly<Partial<Record<string, readonly DocumentListStatusFilter[]>>>

// An indexing notice scopes the list independently of its lifecycle status.
const INDEXING_FILTERS = {
  vectorgap: 'vector_gap',
  graphgap: 'graph_gap',
  graphready: 'graph_ready',
} as const satisfies Record<string, DocumentIndexingFilter>

export type IndexingFilterBucket = keyof typeof INDEXING_FILTERS

function indexingBucketFor(status: string | null): IndexingFilterBucket | null {
  return status && Object.hasOwn(INDEXING_FILTERS, status) ? (status as IndexingFilterBucket) : null
}

export type SortValue = `${DocumentListSortKey}:${DocumentListSortOrder}`

const SORT_PARTS: Record<
  SortValue,
  { sortBy: DocumentListSortKey; sortOrder: DocumentListSortOrder }
> = {
  'uploaded_at:desc': { sortBy: 'uploaded_at', sortOrder: 'desc' },
  'uploaded_at:asc': { sortBy: 'uploaded_at', sortOrder: 'asc' },
  'file_name:asc': { sortBy: 'file_name', sortOrder: 'asc' },
  'file_name:desc': { sortBy: 'file_name', sortOrder: 'desc' },
  'file_type:asc': { sortBy: 'file_type', sortOrder: 'asc' },
  'file_type:desc': { sortBy: 'file_type', sortOrder: 'desc' },
  'file_size:asc': { sortBy: 'file_size', sortOrder: 'asc' },
  'file_size:desc': { sortBy: 'file_size', sortOrder: 'desc' },
  'status:asc': { sortBy: 'status', sortOrder: 'asc' },
  'status:desc': { sortBy: 'status', sortOrder: 'desc' },
  'cost:asc': { sortBy: 'cost', sortOrder: 'asc' },
  'cost:desc': { sortBy: 'cost', sortOrder: 'desc' },
  'pipeline_time:asc': { sortBy: 'pipeline_time', sortOrder: 'asc' },
  'pipeline_time:desc': { sortBy: 'pipeline_time', sortOrder: 'desc' },
  'finished_at:asc': { sortBy: 'finished_at', sortOrder: 'asc' },
  'finished_at:desc': { sortBy: 'finished_at', sortOrder: 'desc' },
}

export type UploadQueueItem = {
  id: string
  name: string
  state: 'uploading' | 'done' | 'error'
  error?: string | undefined
  errorAction?: string | undefined
  errorDiagnosticCode?: string | undefined
  errorDiagnosticMessage?: string | undefined
}

export type DocumentsTableState = {
  pageSize: PageSizeOption
  sort: TableSortState<DocumentListSortKey>
}

export type UpdateSearchParamState = ReturnType<
  typeof useDocumentsPageUrlState
>['updateSearchParamState']

const DOCUMENTS_TABLE_ID = 'documents.list'
const DOCUMENTS_COLUMNS_TABLE_ID = 'documents.list.columns'
const DEFAULT_SORT_VALUE: SortValue = 'uploaded_at:desc'
const DEFAULT_DOCUMENTS_TABLE_STATE: DocumentsTableState = {
  pageSize: DEFAULT_PAGE_SIZE,
  sort: { key: 'uploaded_at', direction: 'desc' },
}

const PAGE_SIZE_OPTION_VALUES = new Set<number>(PAGE_SIZE_OPTIONS)

function isPageSizeOption(value: number): value is PageSizeOption {
  return PAGE_SIZE_OPTION_VALUES.has(value)
}

function parsePageSize(
  value: string | null | undefined,
  fallback: PageSizeOption = DEFAULT_PAGE_SIZE,
): PageSizeOption {
  const parsed = Number.parseInt(value ?? '', 10)
  if (isPageSizeOption(parsed)) {
    return parsed
  }
  return fallback
}

function parseSortValue(
  raw: string | null | undefined,
  fallback: SortValue = DEFAULT_SORT_VALUE,
): SortValue {
  return raw && Object.hasOwn(SORT_PARTS, raw) ? (raw as SortValue) : fallback
}

export function splitSortValue(sort: SortValue): {
  sortBy: DocumentListSortKey
  sortOrder: DocumentListSortOrder
} {
  return SORT_PARTS[sort]
}

function sortPreferenceToSortValue(sort: TableSortState<DocumentListSortKey>): SortValue {
  if (!sort) return DEFAULT_SORT_VALUE
  return parseSortValue(`${sort.key}:${sort.direction}`)
}

function sortValueToPreference(sort: SortValue): TableSortState<DocumentListSortKey> {
  const parts = splitSortValue(sort)
  return { key: parts.sortBy, direction: parts.sortOrder }
}

function parseDocumentsTableState(raw: unknown): DocumentsTableState {
  const record = isStorageRecord(raw) ? raw : {}
  return {
    pageSize: parseNumberOption(
      record.pageSize,
      PAGE_SIZE_OPTIONS,
      DEFAULT_DOCUMENTS_TABLE_STATE.pageSize,
    ),
    sort: parseTableSort(record.sort, DOCUMENT_GRID_COLUMNS, DEFAULT_DOCUMENTS_TABLE_STATE.sort),
  }
}

export function useDocumentsTableState(): [
  DocumentsTableState,
  Dispatch<SetStateAction<DocumentsTableState>>,
] {
  return useTableState<DocumentsTableState>({
    tableId: DOCUMENTS_TABLE_ID,
    defaultValue: DEFAULT_DOCUMENTS_TABLE_STATE,
    parse: parseDocumentsTableState,
  })
}

function parseDocumentsColumnPreferences(raw: unknown): TableColumnPreferences {
  return parseTableColumnPreferences(raw, DOCUMENT_GRID_PREFERENCE_COLUMNS)
}

export function useDocumentsColumnPreferences(
  principalId: string,
): [TableColumnPreferences, Dispatch<SetStateAction<TableColumnPreferences>>] {
  return useTableState<TableColumnPreferences>({
    tableId: DOCUMENTS_COLUMNS_TABLE_ID,
    defaultValue: DEFAULT_TABLE_COLUMN_PREFERENCES,
    parse: parseDocumentsColumnPreferences,
    principalId,
  })
}

/// What the empty list states. "No documents yet" is the true-empty-library
/// sentence; a search or a status filter that matched nothing is a different
/// statement, and an indexing bucket that matched nothing is a third.
const EMPTY_FILTER_MESSAGE = 'documents.noMatchingFilter'
const EMPTY_INDEXING_MESSAGE: Record<IndexingFilterBucket, string> = {
  vectorgap: 'documents.noVectorGaps',
  graphgap: 'documents.noGraphGaps',
  graphready: 'documents.noGraphReady',
}

export function documentsEmptyMessageKey({
  searchQuery,
  indexingBucket,
  hasColumnFilters,
}: {
  searchQuery: string
  indexingBucket: IndexingFilterBucket | null
  hasColumnFilters: boolean
}): string {
  if (searchQuery) return 'documents.noMatchingDocs'
  if (hasColumnFilters) return EMPTY_FILTER_MESSAGE
  if (indexingBucket) return EMPTY_INDEXING_MESSAGE[indexingBucket]
  return 'documents.noDocs'
}

/// Whether the "select all matching" control may be offered. With a known
/// total it appears once the page is fully selected and more rows remain. With
/// an unknown total — the indexing buckets — the cursor is the only signal that
/// more matches exist, so it appears while a next page is still reachable.
export function selectAllMatchingAvailable({
  allVisibleSelected,
  filteredTotal,
  hasMorePages,
  itemCount,
  selectedCount,
}: {
  allVisibleSelected: boolean
  filteredTotal: number | null
  hasMorePages: boolean
  itemCount: number
  selectedCount: number
}): boolean {
  if (itemCount === 0 || !allVisibleSelected) return false
  if (filteredTotal == null) return hasMorePages
  return filteredTotal > itemCount && selectedCount < filteredTotal
}

export function parseCost(value: string | undefined | null): number | null {
  const parsed = Number.parseFloat(value ?? '')
  return Number.isNaN(parsed) ? null : parsed
}

export function documentEditConflict(error: unknown) {
  const problem = getApiProblem(error)
  if (problem?.status === 404) return 'changed'
  if (problem?.status !== 409) return null
  switch (problem.code) {
    case 'conflicting_mutation':
      return 'busy'
    case 'visibility_binding_conflict':
    case 'visibility_intent_required':
    case 'visibility_intent_superseded':
    case 'unreadable_document':
      return 'changed'
    default:
      return null
  }
}

export function reprocessFailureReason(code: string | null | undefined, t: TFunction) {
  switch (code) {
    case 'source_unavailable':
    case 'missing_stored_source':
    case 'stored_source_unavailable':
      return t('documents.reprocessSourceUnavailable')
    case 'visibility_intent_required':
      return t('documents.reprocessPublicationRequired')
    case 'visibility_intent_superseded':
    case 'visibility_binding_conflict':
    case 'stale_revision':
    case 'publication_withheld':
      return t('documents.reprocessVersionChanged')
    case 'conflicting_mutation':
      return t('documents.reprocessAlreadyRunning')
    case 'batch_timeout':
    case 'batch_worker_aborted':
    case 'children_unconfirmed':
      return t('documents.bulkUnconfirmed')
    default:
      return undefined
  }
}

function gridFiltersFromRoute(params: URLSearchParams): GridState['filters'] {
  const filters = parseGridFilters(params.get('filters'), documentFacetDecoders)
  const status = params.get('status')
  if (!filters.status?.length && status && Object.hasOwn(LINK_STATUSES, status)) {
    const values = LINK_STATUSES[status]
    if (values) filters.status = values.map(gridFacetKey)
  }
  return filters
}

/** Encode a server snapshot instant for the URL, or null. */
function serializeSnapshotAt(snapshotAt: string | null | undefined): string | null {
  return snapshotAt && snapshotAt.trim() !== '' ? snapshotAt : null
}

function gridStateFor({
  searchQuery,
  sortParam,
  sortValue,
  filters,
  pageSize,
}: {
  searchQuery: string
  sortParam: string | null
  sortValue: SortValue
  filters: GridState['filters']
  pageSize: PageSizeOption
}): GridState {
  const parts = splitSortValue(sortValue)
  // The server's default order is not a user-selected sort. Clearing an
  // explicit descending sort must leave the header ready to sort ascending.
  const hasSelectedSort = sortParam === sortValue || sortValue !== DEFAULT_SORT_VALUE
  return {
    search: searchQuery,
    sort: hasSelectedSort ? { columnId: parts.sortBy, direction: parts.sortOrder } : null,
    filters,
    // Cursor pagination has no page number; the grid keeps one for the local
    // mode it never uses here. Every scope change resets the cursor stack.
    page: 1,
    pageSize,
  }
}

export function useDocumentsPageUrlState({
  libraryId,
  tableState,
  setTableState,
}: {
  libraryId: string | null
  tableState: DocumentsTableState
  setTableState: Dispatch<SetStateAction<DocumentsTableState>>
}) {
  const [searchParams, setSearchParams] = useQueuedSearchParams()
  const [scope, setScope] = useState({
    libraryId,
    previousScopeSearch: null as string | null,
  })
  if (libraryId !== null && libraryId !== scope.libraryId) {
    setScope({
      libraryId,
      previousScopeSearch: scope.libraryId === null ? null : searchParams.toString(),
    })
  }
  const libraryChanged =
    (libraryId !== null && scope.libraryId !== null && libraryId !== scope.libraryId) ||
    scope.previousScopeSearch === searchParams.toString()
  const searchQuery = searchParams.get('q') ?? ''
  const sortParam = searchParams.get('sort')
  const sortValue = parseSortValue(sortParam, sortPreferenceToSortValue(tableState.sort))
  const selectedDocumentId = libraryChanged ? null : searchParams.get('documentId')
  const indexingBucket = indexingBucketFor(searchParams.get('status'))
  const indexing = indexingBucket ? INDEXING_FILTERS[indexingBucket] : undefined
  const pageSize = parsePageSize(searchParams.get('pageSize'), tableState.pageSize)
  const filters = useMemo(() => gridFiltersFromRoute(searchParams), [searchParams])
  const durationPinned = Boolean(filters.pipeline_time?.length)
  // Suppress the previous library clock before queries run in the new scope.
  // Initial context hydration is not a scope change: a reload retains its pin.
  const snapshotAt =
    libraryChanged && !durationPinned ? null : serializeSnapshotAt(searchParams.get('snapshotAt'))
  const currentScope = useRef({ libraryId, scope })
  useLayoutEffect(() => {
    currentScope.current = { libraryId, scope }
  }, [libraryId, scope])
  const updateSearchParamState = useCallback(
    (
      update:
        | Record<string, string | null>
        | ((params: URLSearchParams) => Record<string, string | null>),
      options?: { replace?: boolean },
    ) => {
      // An upload/selection callback from an unmounted library cannot rewrite
      // the URL owned by the newly selected scope.
      if (currentScope.current.libraryId !== libraryId || currentScope.current.scope !== scope)
        return
      setSearchParams((next) => {
        const updates = typeof update === 'function' ? update(next) : update
        if (Object.hasOwn(updates, 'pageSize')) {
          setTableState((prev) => ({
            ...prev,
            pageSize: parsePageSize(updates.pageSize, DEFAULT_PAGE_SIZE),
          }))
        }
        if (Object.hasOwn(updates, 'sort')) {
          setTableState((prev) => ({
            ...prev,
            sort: sortValueToPreference(parseSortValue(updates.sort, DEFAULT_SORT_VALUE)),
          }))
        }
        for (const [key, value] of Object.entries(updates)) {
          if (value == null || value === '') next.delete(key)
          else next.set(key, value)
        }
        return next
      }, options)
    },
    [libraryId, scope, setSearchParams, setTableState],
  )

  useLayoutEffect(() => {
    if (libraryChanged) {
      updateSearchParamState({ documentId: null, ...(!durationPinned ? { snapshotAt: null } : {}) })
    }
  }, [durationPinned, libraryChanged, updateSearchParamState])

  const gridState = useMemo(
    () => gridStateFor({ searchQuery, sortParam, sortValue, filters, pageSize }),
    [searchQuery, sortParam, sortValue, filters, pageSize],
  )
  const columnFilters = useMemo(() => documentsColumnFilters(filters), [filters])
  const filtersKey = useMemo(() => serializeGridFilters(filters) ?? '', [filters])

  /**
   * Apply a grid transition. Search, sort, filter and page-size changes drop
   * the selected document and normally the duration snapshot pin. An active
   * duration-value filter keeps the clock it was selected against, otherwise a
   * processing row could disappear merely because the clock advanced. Reloads
   * also preserve the pin; an explicit refresh can advance it.
   */
  const applyGridState = useCallback(
    (update: SetStateAction<GridState>) => {
      updateSearchParamState((params) => {
        const currentSortParam = params.get('sort')
        const next =
          typeof update === 'function'
            ? update(
                gridStateFor({
                  searchQuery: params.get('q') ?? '',
                  sortParam: currentSortParam,
                  sortValue: parseSortValue(
                    currentSortParam,
                    sortPreferenceToSortValue(tableState.sort),
                  ),
                  filters: gridFiltersFromRoute(params),
                  pageSize: parsePageSize(params.get('pageSize'), tableState.pageSize),
                }),
              )
            : update
        return {
          q: next.search,
          sort: next.sort ? `${next.sort.columnId}:${next.sort.direction}` : null,
          filters: serializeGridFilters(next.filters),
          status: indexingBucketFor(params.get('status')),
          pageSize: String(next.pageSize),
          documentId: null,
          snapshotAt: next.filters.pipeline_time?.length
            ? serializeSnapshotAt(params.get('snapshotAt'))
            : null,
        }
      })
    },
    [updateSearchParamState, tableState.pageSize, tableState.sort],
  )

  return {
    applyGridState,
    columnFilters,
    filters,
    filtersKey,
    gridState,
    indexing,
    indexingBucket,
    pageSize,
    searchQuery,
    selectedDocumentId,
    snapshotAt,
    sortValue,
    tab: searchParams.get('tab') === 'web' ? ('web' as const) : ('documents' as const),
    updateSearchParamState,
  }
}

export function isLibraryEmpty(
  signals: Readonly<{
    loading: boolean
    loadFailed: boolean
    searchQuery: string
    hasFilters: boolean
    totalCount: number | null
    loadedCount: number
  }>,
): boolean {
  if (signals.loading || signals.loadFailed) return false
  if (signals.searchQuery || signals.hasFilters) return false
  return signals.totalCount === 0 && signals.loadedCount === 0
}

/**
 * Does this screen have any spend to show? The cost strip is hidden entirely
 * when nothing has been charged and nothing went unpriced — an all-zero strip
 * reads as "costs are broken" rather than "nothing has cost anything".
 */
export function hasRecordedSpend(
  spend: Readonly<{
    libraryCost: number | null
    workspaceCost: number | null
    libraryUnpricedCalls: number | null
    workspaceUnpricedCalls: number | null
  }>,
): boolean {
  return (
    spend.libraryCost !== 0 ||
    spend.workspaceCost !== 0 ||
    spend.libraryUnpricedCalls !== 0 ||
    spend.workspaceUnpricedCalls !== 0
  )
}
