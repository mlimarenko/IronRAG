import { describe, expect, it } from 'vitest'

import { ApiError } from '@/shared/api'
import {
  buildPaginationState,
  directPageTargets,
  isInvalidCursorError,
} from './documentsQueryState'

describe('isInvalidCursorError', () => {
  it('recognizes facade and generated-client HTTP 400 errors for an active cursor', () => {
    expect(isInvalidCursorError(new ApiError(400, { detail: 'invalid cursor' }), 'next')).toBe(true)
    expect(isInvalidCursorError({ status: 400, detail: 'invalid cursor' }, 'next')).toBe(true)
    expect(isInvalidCursorError({ response: { status: 400 } }, 'next')).toBe(true)
  })

  it('does not reset the first page or non-400 failures', () => {
    expect(isInvalidCursorError({ status: 400 }, null)).toBe(false)
    expect(isInvalidCursorError({ status: 503 }, 'next')).toBe(false)
  })
})

describe('directPageTargets', () => {
  it('states every page one bounded read proves', () => {
    expect(
      directPageTargets({ currentPage: 1, pageCount: 6, pageCursors: [null], pageSize: 200 }),
    ).toEqual([1, 2, 3, 4, 5, 6])
    expect(
      directPageTargets({ currentPage: 1, pageCount: 100, pageCursors: [null], pageSize: 200 }),
    ).toEqual([1, 2, 3, 4, 5, 6])
    expect(
      directPageTargets({ currentPage: 1, pageCount: 100, pageCursors: [null], pageSize: 100 }),
    ).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])
  })

  it('extends the window from a proven page instead of inventing skipped cursors', () => {
    const pageCursors = [null, undefined, undefined, undefined, undefined, 'cursor-page-6']
    expect(
      directPageTargets({ currentPage: 6, pageCount: 12, pageCursors, pageSize: 200 }),
    ).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])
  })

  it('offers no numbers without a server total', () => {
    expect(
      directPageTargets({ currentPage: 1, pageCount: null, pageCursors: [null], pageSize: 200 }),
    ).toEqual([])
  })
})

describe('buildPaginationState', () => {
  it('derives the visible range from the current proven page', () => {
    const pagination = buildPaginationState({
      canGoNext: false,
      canGoPrevious: true,
      currentPage: 6,
      filteredTotal: 1158,
      itemCount: 158,
      navigating: false,
      pageSize: 200,
      pageTargets: [1, 2, 3, 4, 5, 6],
    })
    expect(pagination.visibleRangeStart).toBe(1001)
    expect(pagination.visibleRangeEnd).toBe(1158)
    expect(pagination.totalPages).toBe(6)
    expect(pagination.currentPageNumber).toBe(6)
  })
})
