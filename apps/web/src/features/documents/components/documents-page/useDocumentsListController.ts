import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { TFunction } from 'i18next'
import { toast } from 'sonner'

import {
  documentsApi,
  getApiProblem,
  type DocumentColumnFilters,
  type DocumentIndexingFilter,
  type DocumentListSortKey,
  type DocumentListSortOrder,
  type DocumentListStatusFilter,
} from '@/shared/api'
import type { DocumentItem, Library } from '@/shared/types'
import type { DocumentSearchRanges } from '@/shared/api/generated'

import { cancellationResult, type DocumentBatch } from './documentBatch'
import {
  reprocessFailureReason,
  selectAllMatchingAvailable,
  type PageSizeOption,
} from './documentsPageState'
import { commandUnconfirmed, useDocumentCommands } from './useDocumentCommands'

type DocumentsListControllerInput = {
  activeLibrary: Library
  activateListPollGrace: () => void
  errorMessage: (error: unknown, fallback: string) => string
  filteredTotal: number | null
  /**
   * Whether the current filter has another cursor page. The indexing buckets
   * carry no total, so this is the only signal that "select all matching" has
   * anything more to collect.
   */
  hasMorePages: boolean
  items: DocumentItem[]
  loadFirstPage: () => Promise<void>
  pageSize: PageSizeOption
  selectionScope: string
  sortBy: DocumentListSortKey
  sortOrder: DocumentListSortOrder
  indexing: DocumentIndexingFilter | undefined
  /** Everything the list is filtering by, repeated for "select all matching". */
  columnFilters: DocumentColumnFilters | undefined
  search: string
  searchStatus: DocumentListStatusFilter[]
  normalizedSearch: string | null
  searchRanges: DocumentSearchRanges | null
  snapshotAt: string | null
  t: TFunction
}

type DocumentListRequest = Parameters<typeof documentsApi.list>[0]

/**
 * The one request the "select all matching" cursor walk builds. Every optional
 * scope is attached only when it is set, so an absent filter stays absent on
 * the wire rather than becoming an empty, fail-closed value.
 */
function buildSelectionRequest(input: {
  libraryId: string
  limit: number
  sortBy: DocumentListSortKey
  sortOrder: DocumentListSortOrder
  cursor: string | null | undefined
  search: string
  searchStatus: DocumentListStatusFilter[]
  normalizedSearch: string | null
  searchRanges: DocumentSearchRanges | null
  snapshotAt: string | null
  columnFilters: DocumentColumnFilters | undefined
  indexing: DocumentIndexingFilter | undefined
}): DocumentListRequest {
  const request: DocumentListRequest = {
    libraryId: input.libraryId,
    limit: input.limit,
    sortBy: input.sortBy,
    sortOrder: input.sortOrder,
    includeTotal: false,
  }
  if (input.cursor) request.cursor = input.cursor
  if (input.search) request.search = input.search
  if (input.searchStatus.length > 0) request.searchStatus = input.searchStatus
  if (input.normalizedSearch) request.normalizedSearch = input.normalizedSearch
  if (input.searchRanges) request.searchRanges = input.searchRanges
  if (input.snapshotAt) request.snapshotAt = input.snapshotAt
  if (input.columnFilters) request.columnFilters = input.columnFilters
  if (input.indexing) request.indexing = input.indexing
  return request
}

export function useDocumentsListController({
  activeLibrary,
  activateListPollGrace,
  errorMessage,
  filteredTotal,
  hasMorePages,
  items,
  loadFirstPage,
  pageSize,
  selectionScope,
  sortBy,
  sortOrder,
  indexing,
  columnFilters,
  search,
  searchStatus,
  normalizedSearch,
  searchRanges,
  snapshotAt,
  t,
}: DocumentsListControllerInput) {
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set())
  const [scope, setScope] = useState(selectionScope)
  if (scope !== selectionScope) {
    setScope(selectionScope)
    setSelectedIds(new Set())
  }
  const [expandingSelection, setExpandingSelection] = useState(false)
  const expansion = useRef<AbortController | null>(null)
  useLayoutEffect(() => () => expansion.current?.abort(), [selectedIds])
  const [batches, setBatches] = useState<DocumentBatch[]>([])
  const { isPending, pendingIds, reprocessDocument, submit } = useDocumentCommands({
    activateListPollGrace,
    loadFirstPage,
    t,
  })

  const clearSelection = useCallback(() => {
    setSelectedIds(new Set())
  }, [])
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented || !selectedIds.size) return
      if (event.target instanceof Element && event.target.closest('[role="dialog"]')) return
      clearSelection()
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [clearSelection, selectedIds.size])

  const toggleSelection = useCallback((id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }, [])
  /**
   * The header checkbox acts on exactly the rows on screen, in one action.
   * Selection is an id set, so ids chosen on another page are untouched.
   */
  const toggleAllVisible = useCallback((checked: boolean, rows: DocumentItem[]) => {
    setSelectedIds((prev) => {
      const next = new Set(prev)
      for (const document of rows) {
        if (checked) next.add(document.id)
        else next.delete(document.id)
      }
      return next
    })
  }, [])

  /**
   * Walks every page the current filter, search and sort produce, not only the
   * loaded page: the same cursor call the list makes, carrying the same column
   * filters, typed search and indexing scope.
   */
  const selectAllMatching = useCallback(async () => {
    if (expansion.current) return
    const request = new AbortController()
    expansion.current = request
    setExpandingSelection(true)
    try {
      const collected = new Set(selectedIds)
      let cursor: string | null | undefined
      let selectionSnapshot = snapshotAt
      while (collected.size < 100_000) {
        const page = await documentsApi.list(
          buildSelectionRequest({
            libraryId: activeLibrary.id,
            limit: pageSize,
            sortBy,
            sortOrder,
            cursor,
            search,
            searchStatus,
            normalizedSearch,
            searchRanges,
            snapshotAt: selectionSnapshot,
            columnFilters,
            indexing,
          }),
          request.signal,
        )
        if (request.signal.aborted) return
        for (const row of page.items) collected.add(row.id)
        selectionSnapshot ??= page.snapshotAt
        if (!page.nextCursor) break
        cursor = page.nextCursor
      }
      setSelectedIds((current) => (current === selectedIds ? collected : current))
    } catch (err) {
      if (!request.signal.aborted) toast.error(errorMessage(err, t('documents.failedToLoad')))
    } finally {
      expansion.current = null
      setExpandingSelection(false)
    }
  }, [
    activeLibrary.id,
    columnFilters,
    errorMessage,
    indexing,
    normalizedSearch,
    pageSize,
    search,
    searchStatus,
    searchRanges,
    snapshotAt,
    selectedIds,
    sortBy,
    sortOrder,
    t,
  ])

  const dismissBatch = useCallback((id: string) => {
    setBatches((current) => current.filter((batch) => batch.id !== id))
  }, [])

  async function runBatch(kind: DocumentBatch['kind']) {
    const ids = Array.from(selectedIds)
    try {
      await submit(
        ids,
        async () => {
          let batch: DocumentBatch
          let remaining: Set<string>
          if (kind === 'cancel') {
            const response = cancellationResult(selectedIds, await documentsApi.batchCancel(ids))
            batch = { ...response.result, id: crypto.randomUUID() }
            remaining = response.remaining
          } else {
            const request =
              kind === 'delete' ? documentsApi.batchDelete : documentsApi.batchReprocess
            const accepted = await request(ids)
            if (
              typeof accepted?.batchOperationId !== 'string' ||
              !accepted.batchOperationId.trim() ||
              accepted.total !== ids.length ||
              accepted.libraryId !== activeLibrary.id ||
              accepted.workspaceId !== activeLibrary.workspaceId
            ) {
              toast.warning(t('documents.commandUnconfirmed'))
              return
            }
            batch = {
              id: accepted.batchOperationId,
              kind,
              total: ids.length,
              libraryId: accepted.libraryId,
              workspaceId: accepted.workspaceId,
            }
            remaining = new Set()
            activateListPollGrace()
          }
          setBatches((current) =>
            current.some(({ id }) => id === batch.id) ? current : [...current, batch],
          )
          setSelectedIds((current) => (current === selectedIds ? remaining : current))
        },
        kind === 'cancel' ? loadFirstPage : undefined,
      )
    } catch (error) {
      if (commandUnconfirmed(error)) {
        toast.warning(t('documents.commandUnconfirmed'))
        return
      }
      if (kind === 'reprocess') {
        toast.error(
          reprocessFailureReason(getApiProblem(error)?.code, t) ??
            t('documents.bulkReprocessFailed'),
        )
      } else {
        const fallback =
          kind === 'cancel' ? t('documents.bulkCancelFailed') : t('documents.bulkDeleteFailed')
        toast.error(errorMessage(error, fallback))
      }
    }
  }

  return {
    batches,
    clearSelection,
    dismissBatch,
    expandingSelection,
    handleBulkCancel: () => runBatch('cancel'),
    handleBulkDelete: () => runBatch('delete'),
    handleBulkReprocess: () => runBatch('reprocess'),
    isSelectionPending: () => isPending(selectedIds),
    pendingIds,
    reprocessDocument,
    selectAllMatching,
    selectedIds,
    setSelectedIds,
    showSelectAllMatching: selectAllMatchingAvailable({
      allVisibleSelected: items.length > 0 && items.every((doc) => selectedIds.has(doc.id)),
      filteredTotal,
      hasMorePages,
      itemCount: items.length,
      selectedCount: selectedIds.size,
    }),
    toggleAllVisible,
    toggleSelection,
  }
}
