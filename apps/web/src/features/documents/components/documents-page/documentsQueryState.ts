import { useCallback, useEffect, useMemo, useState, type SetStateAction } from 'react'

import { getApiProblem, type DocumentIndexingFilter } from '@/shared/api'

import {
  LIST_POLL_GRACE_MS,
  LIST_POLL_INTERVAL_MS,
  SEARCH_DEBOUNCE_MS,
  type PageSizeOption,
  type SortValue,
} from './documentsPageState'

/**
 * The list endpoint clamps `limit` to this value. A direct page jump spends at
 * most one request of this size, so the furthest page it proves is one request
 * away from a cursor the chain already holds; farther numbers stay hidden
 * until the window advances. `apps/api/src/interfaces/http/content/documents.rs`
 * owns the server value.
 */
export const DOCUMENT_CURSOR_PAGE_LIMIT = 1000

/** Cursor for each 1-based page; `undefined` until the chain proves that page. */
export type PageCursorList = Array<string | null | undefined>

export interface CursorPages {
  cursors: PageCursorList
  currentPage: number
}

const FIRST_PAGE: CursorPages = { cursors: [null], currentPage: 1 }

export function isInvalidCursorError(error: unknown, activeCursor: string | null): boolean {
  if (!activeCursor) return false
  const problemStatus = getApiProblem(error)?.status
  if (problemStatus === 400) return true
  if (!error || typeof error !== 'object') return false
  const candidate = error as { status?: unknown; response?: { status?: unknown } }
  return candidate.status === 400 || candidate.response?.status === 400
}

export function useDebouncedSearch(searchQuery: string) {
  const [debouncedSearch, setDebouncedSearch] = useState(searchQuery)
  useEffect(() => {
    const id = window.setTimeout(() => setDebouncedSearch(searchQuery), SEARCH_DEBOUNCE_MS)
    return () => window.clearTimeout(id)
  }, [searchQuery])
  return debouncedSearch
}

/**
 * Page numbers whose cursor this chain can produce. Page 1 starts at `null`;
 * every other page must name a real `nextCursor` from the server. An anchor
 * proves any later page within one maximum-limit read, because the backend
 * validates a cursor against the sort and snapshot, not against the `limit`
 * that produced it. Nothing is synthesized: a page without a known or provable
 * cursor is absent from the list, and the arrows remain the honest path.
 */
/**
 * Whether the chain can name the cursor that starts `targetPage` without
 * inventing one: either the page cursor is stored, or an earlier stored cursor
 * proves it within one maximum-limit interval read.
 */
export function canProvePageCursor({
  targetPage,
  pageCursors,
  pageSize,
}: {
  targetPage: number
  pageCursors: PageCursorList
  pageSize: number
}): boolean {
  if (targetPage < 1) return false
  if (pageCursors[targetPage - 1] !== undefined) return true
  let anchor = targetPage - 1
  while (anchor >= 1 && pageCursors[anchor - 1] === undefined) anchor -= 1
  if (anchor < 1) return false
  const span = (targetPage - anchor) * pageSize
  return span > 0 && span <= DOCUMENT_CURSOR_PAGE_LIMIT
}

export function directPageTargets({
  currentPage,
  pageCount,
  pageCursors,
  pageSize,
}: {
  currentPage: number
  pageCount: number | null
  pageCursors: PageCursorList
  pageSize: number
}): number[] {
  if (pageCount == null || pageCount <= 1) return []
  const reach = Math.max(1, Math.floor(DOCUMENT_CURSOR_PAGE_LIMIT / pageSize))
  const targets = new Set<number>()
  for (let index = 0; index < pageCursors.length; index += 1) {
    if (pageCursors[index] === undefined) continue
    const anchor = index + 1
    targets.add(anchor)
    for (let page = anchor + 1; page <= Math.min(pageCount, anchor + reach); page += 1) {
      targets.add(page)
    }
  }
  targets.add(currentPage)
  return [...targets].filter((page) => page <= pageCount).sort((left, right) => left - right)
}

export function buildPaginationState({
  canGoNext,
  canGoPrevious,
  currentPage,
  filteredTotal,
  itemCount,
  navigating,
  pageSize,
  pageTargets,
}: {
  canGoNext: boolean
  canGoPrevious: boolean
  currentPage: number
  filteredTotal: number | null
  itemCount: number
  navigating: boolean
  pageSize: PageSizeOption
  pageTargets: number[]
}) {
  const visibleRangeStart = itemCount === 0 ? 0 : (currentPage - 1) * pageSize + 1
  const visibleRangeEnd = itemCount === 0 ? 0 : visibleRangeStart + itemCount - 1
  return {
    canGoNext,
    canGoPrevious,
    currentPageNumber: currentPage,
    navigating,
    pageSize,
    pageTargets,
    show: itemCount > 0 || currentPage > 1 || canGoNext || (filteredTotal ?? 0) > 0,
    totalPages:
      filteredTotal != null && filteredTotal > 0
        ? Math.max(1, Math.ceil(filteredTotal / pageSize))
        : null,
    visibleRangeEnd,
    visibleRangeStart,
  }
}

/**
 * The cursor chain of one list scope. Unlike a stack, a proven page can sit
 * beyond an unproven one after a direct jump, so each page keeps its own slot.
 * A scope change discards the whole chain.
 */
export function useCursorPages({
  activeLibraryId,
  debouncedSearch,
  filtersKey,
  pageSize,
  snapshotAt,
  sortValue,
  indexing,
  locale,
}: {
  activeLibraryId: string | null
  debouncedSearch: string
  filtersKey: string
  pageSize: PageSizeOption
  snapshotAt: string | null
  sortValue: SortValue
  indexing: DocumentIndexingFilter | undefined
  locale: string
}) {
  const cursorScopeKey = useMemo(
    () =>
      JSON.stringify([
        activeLibraryId,
        debouncedSearch,
        filtersKey,
        sortValue,
        indexing,
        locale,
        pageSize,
        snapshotAt,
      ]),
    [
      activeLibraryId,
      debouncedSearch,
      filtersKey,
      indexing,
      locale,
      pageSize,
      snapshotAt,
      sortValue,
    ],
  )
  const [state, setState] = useState<{ scopeKey: string } & CursorPages>({
    scopeKey: '',
    ...FIRST_PAGE,
  })
  const active: CursorPages =
    state.scopeKey === cursorScopeKey
      ? { cursors: state.cursors, currentPage: state.currentPage }
      : FIRST_PAGE
  const setCursorPages = useCallback(
    (action: SetStateAction<CursorPages>) => {
      setState((prev) => {
        const current: CursorPages =
          prev.scopeKey === cursorScopeKey
            ? { cursors: prev.cursors, currentPage: prev.currentPage }
            : FIRST_PAGE
        const next = typeof action === 'function' ? action(current) : action
        if (next === current) return prev
        return { scopeKey: cursorScopeKey, ...next }
      })
    },
    [cursorScopeKey],
  )
  return {
    cursorScopeKey,
    currentPage: active.currentPage,
    pageCursors: active.cursors,
    setCursorPages,
  }
}

export function useListPollGrace() {
  const [listPollGraceUntil, setListPollGraceUntil] = useState(0)
  const [listPollClockMs, setListPollClockMs] = useState(0)
  const activateListPollGrace = useCallback(() => {
    const now = Date.now()
    setListPollClockMs(now)
    setListPollGraceUntil(now + LIST_POLL_GRACE_MS)
  }, [])
  useEffect(() => {
    if (listPollGraceUntil <= listPollClockMs) return
    const timeoutMs = Math.min(LIST_POLL_INTERVAL_MS, listPollGraceUntil - listPollClockMs)
    const timeoutId = window.setTimeout(() => setListPollClockMs(Date.now()), timeoutMs)
    return () => window.clearTimeout(timeoutId)
  }, [listPollClockMs, listPollGraceUntil])
  return {
    activateListPollGrace,
    shouldPoll: listPollGraceUntil > listPollClockMs,
  }
}
