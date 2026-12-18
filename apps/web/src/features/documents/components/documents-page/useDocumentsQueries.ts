import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { TFunction } from 'i18next'

import {
  queries,
  documentListQuery,
  type documentsApi,
  getApiProblem,
  unwrap,
  type DocumentColumnFilters,
  type DocumentIndexingFilter,
} from '@/shared/api'
import { Content, type ListContentDocumentsData } from '@/shared/api/generated'
import type { DocumentItem, Library, Locale, Workspace } from '@/shared/types'
import { mapListItem } from '@/features/documents/model/documentAdapter'
import {
  deriveDocumentSearch,
  type DocumentSearchDerivation,
} from '@/features/documents/model/documentsSearch'

import {
  documentEditConflict,
  LIST_POLL_INTERVAL_MS,
  TERMINAL_RUN_STATES,
  parseCost,
  splitSortValue,
  type PageSizeOption,
  type SortValue,
  type UpdateSearchParamState,
} from './documentsPageState'
import {
  buildPaginationState,
  directPageTargets,
  DOCUMENT_CURSOR_PAGE_LIMIT,
  isInvalidCursorError,
  useCursorPages,
  useDebouncedSearch,
  useListPollGrace,
  type PageCursorList,
} from './documentsQueryState'
import { useDocumentFacets } from './useDocumentFacets'
import { useInspectorQueries } from './useInspectorQueries'

type DocumentListQuery = NonNullable<ListContentDocumentsData['query']>

/// Re-reads a cost summary only while the backend reports it reconciling. Long
/// enough to be gentle on the API, short enough that the cell stops saying
/// "updating" shortly after the worker repairs the generation.
const COST_RECONCILE_POLL_INTERVAL_MS = 10_000

export function costSummaryPollInterval(query: {
  state: { data: { costRollupFreshness?: string } | undefined }
}): number | false {
  return query.state.data?.costRollupFreshness === 'reconciling'
    ? COST_RECONCILE_POLL_INTERVAL_MS
    : false
}

type UseDocumentsQueriesInput = {
  activeLibrary: Library | null
  activeWorkspace: Workspace | null
  webTabActive: boolean
  locale: Locale
  pageSize: PageSizeOption
  searchQuery: string
  selectedDocumentId: string | null
  sortValue: SortValue
  indexing: DocumentIndexingFilter | undefined
  columnFilters: DocumentColumnFilters | undefined
  filtersKey: string
  snapshotAt: string | null
  t: TFunction
  updateSearchParamState: UpdateSearchParamState
}

export interface DocumentListQueryInput {
  cursor: string | null
  pageSize: number
  sortValue: SortValue
  derivation: DocumentSearchDerivation
  columnFilters: DocumentColumnFilters | undefined
  indexing: DocumentIndexingFilter | undefined
  snapshotAt: string | null
  includeTotal?: boolean
}

type DocumentListRequest = Parameters<typeof documentsApi.list>[0]

/**
 * Outcome of the one bounded interval read a direct page jump makes. The caller
 * must separate a missing page from a temporary failure: only the latter is a
 * visible error, while a 400 or a null continuation reconciles the chain.
 */
type SpanFetchResult =
  | { kind: 'cursor'; cursor: string }
  | { kind: 'end' }
  | { kind: 'invalid-cursor' }
  | { kind: 'failed'; error: unknown }
  | { kind: 'aborted' }

/**
 * The scoped request fields, without the library path. The list, a direct page
 * jump and any other cursor walk share it, so a jump cannot carry a different
 * sort, filter or snapshot than the page it started from.
 */
export function buildDocumentListParams({
  cursor,
  pageSize,
  sortValue,
  derivation,
  columnFilters,
  indexing,
  snapshotAt,
  includeTotal = true,
}: DocumentListQueryInput): Omit<DocumentListRequest, 'libraryId'> {
  const { sortBy, sortOrder } = splitSortValue(sortValue)
  return {
    limit: pageSize,
    sortBy,
    sortOrder,
    includeTotal,
    ...(cursor ? { cursor } : {}),
    ...(derivation.search ? { search: derivation.search } : {}),
    searchStatus: derivation.searchStatus,
    ...(derivation.normalizedSearch ? { normalizedSearch: derivation.normalizedSearch } : {}),
    ...(derivation.searchRanges ? { searchRanges: derivation.searchRanges } : {}),
    ...(columnFilters ? { columnFilters } : {}),
    ...(snapshotAt ? { snapshotAt } : {}),
    ...(indexing ? { indexing } : {}),
  }
}

/**
 * The exact query object the list transport is called with. One pure builder so
 * a test can assert the request shape — including that a cost header change
 * arrives as `sortBy: 'cost'` on every page, not as a page-scoped reorder — and
 * so the hook cannot drift from what it claims to send.
 */
export function buildDocumentListQuery(input: DocumentListQueryInput): DocumentListQuery {
  return documentListQuery(buildDocumentListParams(input))
}

export function useDocumentsQueries({
  activeLibrary,
  activeWorkspace,
  webTabActive,
  locale,
  pageSize,
  searchQuery,
  selectedDocumentId,
  sortValue,
  indexing,
  columnFilters,
  filtersKey,
  snapshotAt,
  t,
  updateSearchParamState,
}: UseDocumentsQueriesInput) {
  const activeLibraryId = activeLibrary?.id ?? null
  const [selectedDocSnapshot, setSelectedDocSnapshot] = useState<DocumentItem | null>(null)
  const [navigating, setNavigating] = useState(false)
  const [navigationFailure, setNavigationFailure] = useState<{
    cursors: PageCursorList
    currentPage: number
    target: number
    message: string
  } | null>(null)
  const [actualizeVersion, setActualizeVersion] = useState(0)
  const navigationAbortRef = useRef<AbortController | null>(null)
  const navigationGenerationRef = useRef(0)
  const previousTotalRef = useRef<number | null>(null)
  const debouncedSearch = useDebouncedSearch(searchQuery)
  const { cursorScopeKey, currentPage, pageCursors, setCursorPages } = useCursorPages({
    activeLibraryId,
    debouncedSearch,
    filtersKey,
    pageSize,
    snapshotAt,
    sortValue,
    indexing,
    locale,
  })
  const { activateListPollGrace, shouldPoll } = useListPollGrace()

  const listQueryRefetchRef = useRef<(() => Promise<unknown>) | null>(null)
  const cursorScopeKeyRef = useRef(cursorScopeKey)
  useEffect(() => {
    cursorScopeKeyRef.current = cursorScopeKey
  }, [cursorScopeKey])
  /**
   * One generation owns one navigation. A newer request aborts the older
   * interval read and the older generation may no longer write page state.
   */
  const cancelPageNavigation = useCallback(() => {
    navigationAbortRef.current?.abort()
    navigationAbortRef.current = null
    navigationGenerationRef.current += 1
    setNavigating(false)
  }, [])
  const resetCursorChain = useCallback(() => {
    cancelPageNavigation()
    setNavigationFailure(null)
    setCursorPages({ cursors: [null], currentPage: 1 })
  }, [cancelPageNavigation, setCursorPages])
  const activeCursor = pageCursors[currentPage - 1] ?? null
  /**
   * A failure belongs to the exact chain and page it was raised on. Any reset
   * replaces the cursor array, so an obsolete error disappears without an
   * effect writing state.
   */
  const activeNavigationFailure =
    navigationFailure?.cursors === pageCursors && navigationFailure.currentPage === currentPage
      ? navigationFailure
      : null
  const { sortBy, sortOrder } = splitSortValue(sortValue)
  // One derivation owns the literal search, the derived-status buckets whose
  // localized label matches it and the Intl-normalized spelling. No caller
  // re-derives them, so list and facet requests always agree.
  const derivation = useMemo(
    () => deriveDocumentSearch(debouncedSearch, locale, t),
    [debouncedSearch, locale, t],
  )

  /**
   * Adopt the server snapshot once and keep it for the whole cursor chain. A
   * duration facet selected later therefore counts against the same instant as
   * the page it opens; a manual refresh or a scope change starts a new clock.
   */
  const adoptSnapshot = useCallback(
    (snapshot: string | null) => {
      if (!snapshot || searchQuery !== debouncedSearch) return
      if (snapshotAt === null) {
        updateSearchParamState({ snapshotAt: snapshot })
      }
    },
    [debouncedSearch, searchQuery, snapshotAt, updateSearchParamState],
  )

  const listQueryParameters = useMemo(
    () =>
      buildDocumentListQuery({
        cursor: activeCursor,
        pageSize,
        sortValue,
        derivation,
        columnFilters,
        indexing,
        snapshotAt,
      }),
    [activeCursor, columnFilters, derivation, indexing, pageSize, snapshotAt, sortValue],
  )
  const listQuery = useQuery({
    ...queries.listContentDocumentsOptions({
      path: { libraryId: activeLibraryId ?? '' },
      query: listQueryParameters,
    }),
    enabled: !!activeLibraryId,
    placeholderData: keepPreviousData,
    staleTime: 0,
    refetchInterval: (q) => {
      const hasInFlight = (q.state.data?.items ?? []).some(
        (doc) => doc.status === 'queued' || doc.status === 'processing',
      )
      if (hasInFlight || shouldPoll) return LIST_POLL_INTERVAL_MS
      return q.state.data?.costRollupFreshness === 'reconciling'
        ? COST_RECONCILE_POLL_INTERVAL_MS
        : false
    },
    refetchIntervalInBackground: false,
  })
  useEffect(() => {
    navigationAbortRef.current?.abort()
    navigationAbortRef.current = null
  }, [cursorScopeKey])
  useEffect(() => {
    if (!isInvalidCursorError(listQuery.error, activeCursor)) return
    navigationAbortRef.current?.abort()
    navigationAbortRef.current = null
    setCursorPages(() => ({ cursors: [null], currentPage: 1 }))
  }, [activeCursor, listQuery.error, setCursorPages])
  // A cost-dependent read (cost sort, or a cost column filter) that meets a
  // reconciling rollup returns an explicit pending page with no continuation.
  // Drop the cost cursor chain so the very next page is a first page; the
  // pinned snapshot clock in the URL is untouched, so duration semantics keep
  // their instant. The summary poll (10s, reconciling only) then brings the
  // page back when the rollup turns current.
  // The library rollup is reconciling: a cost-dependent list read returns an
  // explicit pending page, and every cost cell is withheld. Distinct from an
  // empty match — the grid must not claim "no documents match" for that.
  const costReconciling = listQuery.data?.costRollupFreshness === 'reconciling'
  const scopePending = listQuery.data?.scopePending === true && !listQuery.isPlaceholderData
  // Pinning the server clock changes the query key. A row mounted before that
  // transition would lose keyboard focus when the grid switches to pending.
  const pinningSnapshot = snapshotAt === null && Boolean(listQuery.data?.snapshotAt)
  useEffect(() => {
    if (!scopePending) return
    if (currentPage <= 1) return
    navigationAbortRef.current?.abort()
    navigationAbortRef.current = null
    setCursorPages(() => ({ cursors: [null], currentPage: 1 }))
  }, [currentPage, scopePending, setCursorPages])
  /**
   * Record the cursor this page was opened with and the real `nextCursor` the
   * server returned. When the continuation changes, every later page was
   * derived from the previous chain and is no longer valid, so it is dropped.
   * A null continuation is recorded as "unknown", never as a cursor token.
   */
  useEffect(() => {
    if (listQuery.isPlaceholderData || scopePending || !listQuery.data) return
    const nextCursor = listQuery.data.nextCursor ?? null
    setCursorPages((prev) => {
      const stored = nextCursor ?? undefined
      const sameNext = prev.cursors[prev.currentPage] === stored
      if (prev.cursors[prev.currentPage - 1] === activeCursor && sameNext) {
        return prev
      }
      const cursors = [...prev.cursors]
      cursors[prev.currentPage - 1] = activeCursor
      if (!sameNext || stored === undefined) cursors.length = prev.currentPage
      if (stored !== undefined) cursors[prev.currentPage] = stored
      return { cursors, currentPage: prev.currentPage }
    })
  }, [activeCursor, listQuery.data, listQuery.isPlaceholderData, scopePending, setCursorPages])
  useEffect(() => {
    if (!listQuery.isPlaceholderData) adoptSnapshot(listQuery.data?.snapshotAt ?? null)
  }, [adoptSnapshot, listQuery.data?.snapshotAt, listQuery.isPlaceholderData, listQueryParameters])
  useEffect(() => {
    listQueryRefetchRef.current = listQuery.refetch
  }, [listQuery.refetch])
  /**
   * A rejected cursor or an interval without a continuation reconciles the
   * chain from the first page; this re-read makes that first page describe the
   * list as it is now, even when the current page did not change.
   */
  useEffect(() => {
    if (actualizeVersion === 0) return
    void listQueryRefetchRef.current?.()
  }, [actualizeVersion])

  const loadFirstPage = useCallback(async () => {
    // A manual refresh may start a new clock; the pin exists to keep an
    // in-progress filtered chain stable, not to freeze a stale instant.
    updateSearchParamState({ snapshotAt: null })
    resetCursorChain()
    await listQueryRefetchRef.current?.()
  }, [resetCursorChain, updateSearchParamState])

  const facetScope = useMemo(
    () => ({
      columnFilters,
      search: derivation.search,
      searchStatus: derivation.searchStatus,
      normalizedSearch: derivation.normalizedSearch,
      searchRanges: derivation.searchRanges,
      indexing,
      ids: undefined,
      snapshotAt,
    }),
    [columnFilters, derivation, indexing, snapshotAt],
  )
  const { serverFacets } = useDocumentFacets({
    libraryId: activeLibraryId,
    enabled: !!activeLibraryId,
    locale,
    onSnapshot: adoptSnapshot,
    scope: facetScope,
    t,
  })

  const libraryCostQuery = useQuery({
    ...queries.getLibraryCostSummaryOptions({
      path: { libraryId: activeLibraryId ?? '' },
    }),
    enabled: !!activeLibraryId,
    staleTime: 30_000,
    // Poll only while the owning rollup reports itself reconciling; a current
    // summary is left to its normal 30s staleness and an unmounted page stops
    // the interval automatically.
    refetchInterval: costSummaryPollInterval,
  })
  const workspaceCostQuery = useQuery({
    ...queries.getWorkspaceCostSummaryOptions({
      path: { workspaceId: activeWorkspace?.id ?? '' },
    }),
    enabled: !!activeWorkspace?.id,
    staleTime: 30_000,
    refetchInterval: costSummaryPollInterval,
  })
  const webRunsQuery = useQuery({
    ...queries.listContentWebIngestRunsOptions({
      query: { libraryId: activeLibraryId ?? '', limit: 50 },
    }),
    enabled: !!activeLibraryId && webTabActive,
    staleTime: 0,
    refetchInterval: ({ state }) =>
      !state.error && state.data?.some((run) => !TERMINAL_RUN_STATES.has(run.runState))
        ? LIST_POLL_INTERVAL_MS
        : false,
  })
  const { refetch: refetchWebRuns } = webRunsQuery
  const refreshWebRuns = useCallback(async () => {
    await refetchWebRuns()
  }, [refetchWebRuns])

  const items = useMemo(
    () =>
      (listQuery.data?.items ?? []).map((raw) =>
        mapListItem(raw, t, listQuery.data?.costRollupFreshness),
      ),
    [listQuery.data, t],
  )

  // Deep-link fallback: when the URL carries a `documentId` that is not on
  // the currently loaded list page (e.g. the Graph view's "open document"
  // action on a document buried thousands of rows deep), resolve that one
  // document through the *same* list endpoint — filtered by id — so it runs
  // through the shared `mapListItem` derivation. This is the single
  // source of truth for a `DocumentItem`: no parallel detail→item mapper
  // that would have to re-derive the server-side `status`/`readiness`
  // buckets client-side.
  const isSelectedOnPage =
    !!selectedDocumentId && items.some((doc) => doc.id === selectedDocumentId)
  const needsSelectedFallback = !!activeLibraryId && !!selectedDocumentId && !isSelectedOnPage
  const selectedFallbackQuery = useQuery({
    ...queries.listContentDocumentsOptions({
      path: { libraryId: activeLibraryId ?? '' },
      query: {
        ids: selectedDocumentId ?? '',
        limit: 1,
        ...(snapshotAt ? { snapshotAt } : {}),
      },
    }),
    enabled: needsSelectedFallback,
    staleTime: 0,
  })
  const selectedFallbackDoc = useMemo(() => {
    if (!selectedDocumentId) return null
    const raw = (selectedFallbackQuery.data?.items ?? []).find(
      (item) => item.id === selectedDocumentId,
    )
    return raw ? mapListItem(raw, t, selectedFallbackQuery.data?.costRollupFreshness) : null
  }, [selectedDocumentId, selectedFallbackQuery.data, t])

  const selectedDoc = useMemo(() => {
    if (!selectedDocumentId) return null
    return (
      items.find((doc) => doc.id === selectedDocumentId) ??
      (selectedDocSnapshot?.id === selectedDocumentId ? selectedDocSnapshot : null) ??
      selectedFallbackDoc
    )
  }, [items, selectedDocSnapshot, selectedDocumentId, selectedFallbackDoc])
  const inspector = useInspectorQueries(selectedDoc)

  const selectDoc = useCallback(
    (doc: DocumentItem, syncQuery = true) => {
      if (syncQuery) updateSearchParamState({ documentId: doc.id })
      setSelectedDocSnapshot(doc)
    },
    [updateSearchParamState],
  )
  const clearSelectedDoc = useCallback(() => {
    setSelectedDocSnapshot((current) => (current?.id === selectedDocumentId ? null : current))
    updateSearchParamState((params) =>
      params.get('documentId') === selectedDocumentId ? { documentId: null } : {},
    )
  }, [selectedDocumentId, updateSearchParamState])
  const errorMessage = useCallback(
    (error: unknown, fallback: string) =>
      documentEditConflict(error) === 'busy' ? t('documents.mutationConflict') : fallback,
    [t],
  )
  const filteredTotal = listQuery.data?.totalCount ?? null
  const pageCount =
    filteredTotal != null && filteredTotal > 0
      ? Math.max(1, Math.ceil(filteredTotal / pageSize))
      : null
  const isLoading = listQuery.isLoading && !!activeLibraryId
  const chainSnapshot = listQuery.data?.snapshotAt ?? snapshotAt
  /**
   * A total is a boundary for the cursor chain, not a snapshot guarantee: a
   * document added outside `snapshotAt` can still enter the list. When the
   * server's total changes, every page beyond the first was derived from the
   * old boundary and must be proven again.
   */
  useEffect(() => {
    const previous = previousTotalRef.current
    previousTotalRef.current = filteredTotal
    if (previous == null || filteredTotal == null || previous === filteredTotal) return
    // On the first page the list response itself supplies the new
    // continuation, so no dependent slot survives without being compared.
    if (currentPage <= 1) return
    navigationAbortRef.current?.abort()
    navigationAbortRef.current = null
    setCursorPages(() => ({ cursors: [null], currentPage: 1 }))
  }, [currentPage, filteredTotal, setCursorPages])

  /**
   * One bounded read from an already known cursor. Its `nextCursor` is the
   * cursor for the page that starts after those rows, so a jump reads the
   * interval, never the whole preceding chain. The request carries the same
   * sort, filters and snapshot the list uses, and can be aborted when a newer
   * generation starts.
   */
  const fetchSpanCursor = useCallback(
    async (span: number, cursor: string | null, signal: AbortSignal): Promise<SpanFetchResult> => {
      if (!activeLibraryId) return { kind: 'failed', error: null }
      try {
        const result = await Content.listContentDocuments({
          path: { libraryId: activeLibraryId },
          query: documentListQuery(
            buildDocumentListParams({
              cursor,
              pageSize: span,
              sortValue,
              derivation,
              columnFilters,
              indexing,
              snapshotAt: chainSnapshot,
              includeTotal: false,
            }),
          ),
          signal,
        })
        const page = unwrap(result)
        return page.nextCursor ? { kind: 'cursor', cursor: page.nextCursor } : { kind: 'end' }
      } catch (error) {
        if (signal.aborted) return { kind: 'aborted' }
        if (getApiProblem(error)?.status === 400) return { kind: 'invalid-cursor' }
        return { kind: 'failed', error }
      }
    },
    [activeLibraryId, chainSnapshot, columnFilters, derivation, indexing, sortValue],
  )

  const navigateToPage = useCallback(
    async (target: number) => {
      if (!activeLibraryId || target < 1) return
      if (pageCount != null && target > pageCount) return
      const startPage = currentPage
      if (target === startPage) return
      const generation = navigationGenerationRef.current + 1
      navigationGenerationRef.current = generation
      navigationAbortRef.current?.abort()
      navigationAbortRef.current = null
      setNavigating(false)
      setNavigationFailure(null)

      const known = pageCursors[target - 1]
      if (known !== undefined) {
        setCursorPages((prev) => {
          if (navigationGenerationRef.current !== generation) return prev
          if (prev.currentPage !== startPage) return prev
          // A stable total and first boundary do not prove later offsets after
          // concurrent inserts and deletions. Rebuild the suffix on the next visit.
          return { cursors: prev.cursors.slice(0, target), currentPage: target }
        })
        return
      }
      let anchor = target - 1
      while (anchor >= 1 && pageCursors[anchor - 1] === undefined) anchor -= 1
      if (anchor < 1) return
      const span = (target - anchor) * pageSize
      if (span <= 0 || span > DOCUMENT_CURSOR_PAGE_LIMIT) return

      const controller = new AbortController()
      navigationAbortRef.current = controller
      setNavigating(true)
      try {
        const result = await fetchSpanCursor(
          span,
          pageCursors[anchor - 1] ?? null,
          controller.signal,
        )
        if (controller.signal.aborted || navigationGenerationRef.current !== generation) return
        if (cursorScopeKeyRef.current !== cursorScopeKey) return
        switch (result.kind) {
          case 'aborted':
            return
          case 'cursor':
            setCursorPages((prev) => {
              if (navigationGenerationRef.current !== generation) return prev
              if (prev.currentPage !== startPage) return prev
              const cursors = prev.cursors.slice(0, anchor)
              cursors[target - 1] = result.cursor
              return { cursors, currentPage: target }
            })
            return
          case 'invalid-cursor':
          case 'end':
            // A cursor the server rejects, or an interval with no continuation,
            // means the chain no longer describes the list. Reconcile from the
            // first page and re-read it instead of keeping a page the server
            // cannot prove.
            resetCursorChain()
            setActualizeVersion((value) => value + 1)
            return
          case 'failed':
            setNavigationFailure({
              cursors: pageCursors,
              currentPage: startPage,
              target,
              message: t('documents.paginationFailed'),
            })
            return
        }
      } finally {
        if (navigationGenerationRef.current === generation) {
          navigationAbortRef.current = null
          setNavigating(false)
        }
      }
    },
    [
      activeLibraryId,
      currentPage,
      cursorScopeKey,
      fetchSpanCursor,
      pageCount,
      pageCursors,
      pageSize,
      resetCursorChain,
      setCursorPages,
      t,
    ],
  )

  const retryPageNavigation = useCallback(() => {
    const target = activeNavigationFailure?.target
    if (target == null) return
    void navigateToPage(target)
  }, [activeNavigationFailure, navigateToPage])

  const goToNextPage = useCallback(() => {
    void navigateToPage(currentPage + 1)
  }, [currentPage, navigateToPage])
  const goToPreviousPage = useCallback(() => {
    void navigateToPage(currentPage - 1)
  }, [currentPage, navigateToPage])
  const goToPage = useCallback(
    (target: number) => {
      void navigateToPage(target)
    },
    [navigateToPage],
  )

  const canGoPrevious = currentPage > 1
  /**
   * A page number is not permission to move: the next page exists only when
   * the response for the page in view supplied a real continuation for this
   * exact composition.
   */
  const hasConfirmedNext =
    !listQuery.isPlaceholderData && (listQuery.data?.nextCursor ?? null) != null
  const canGoNext =
    !navigating && hasConfirmedNext && (pageCount == null || currentPage < pageCount)
  const pageTargets = directPageTargets({
    currentPage,
    pageCount,
    pageCursors,
    pageSize,
  })
  const pagination = {
    ...buildPaginationState({
      canGoNext,
      canGoPrevious,
      currentPage,
      filteredTotal,
      itemCount: items.length,
      navigating,
      pageSize,
      pageTargets,
    }),
    goToNextPage,
    goToPage,
    goToPreviousPage,
    paginationError: activeNavigationFailure?.message ?? null,
    retryPagination: retryPageNavigation,
  }

  return {
    snapshotAt: listQuery.data?.snapshotAt ?? snapshotAt,
    costReconciling,
    isScopePending:
      searchQuery !== debouncedSearch ||
      pinningSnapshot ||
      listQuery.isPlaceholderData ||
      scopePending,
    activateListPollGrace,
    clearSelectedDoc,
    debouncedSearch,
    errorMessage,
    fetchSelectedDetail: inspector.fetchSelectedDetail,
    filteredTotal,
    inspectorLifecycle: inspector.inspectorLifecycle,
    inspectorDetailPending: inspector.inspectorDetailPending,
    isLoading,
    items,
    libraryCostSummary: libraryCostQuery.data ?? null,
    libraryCost: parseCost(libraryCostQuery.data?.totalCost),
    libraryCostCoverage: libraryCostQuery.data?.costCoverage ?? null,
    libraryCostFreshness: libraryCostQuery.data?.costRollupFreshness ?? null,
    libraryUnpricedCalls: libraryCostQuery.data?.unpricedProviderCallCount ?? null,
    loadError: listQuery.error ? errorMessage(listQuery.error, t('documents.failedToLoad')) : null,
    loadFirstPage,
    pagination,
    refreshWebRuns,
    searchDerivation: derivation,
    selectDoc,
    selectedDoc: inspector.document,
    serverFacets,
    sortBy,
    sortOrder,
    webRuns: webRunsQuery.data ?? [],
    webRunsFailed: webRunsQuery.isError,
    webRunsRefreshing: webRunsQuery.isFetching,
    workspaceCostSummary: workspaceCostQuery.data ?? null,
    workspaceCost: parseCost(workspaceCostQuery.data?.totalCost),
    workspaceCostCoverage: workspaceCostQuery.data?.costCoverage ?? null,
    workspaceCostFreshness: workspaceCostQuery.data?.costRollupFreshness ?? null,
    workspaceUnpricedCalls: workspaceCostQuery.data?.unpricedProviderCallCount ?? null,
  }
}
