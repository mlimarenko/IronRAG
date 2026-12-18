import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, renderHook, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { createElement } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { DocumentItem, Library } from '@/shared/types'

const mocks = vi.hoisted(() => ({
  batchCancel: vi.fn(),
  batchDelete: vi.fn(),
  batchReprocess: vi.fn(),
  list: vi.fn(),
  reprocess: vi.fn(),
}))

vi.mock('@/shared/api', () => ({
  getApiProblem: (error: unknown) => error,
  documentsApi: {
    batchCancel: mocks.batchCancel,
    batchDelete: mocks.batchDelete,
    batchReprocess: mocks.batchReprocess,
    list: mocks.list,
    reprocess: mocks.reprocess,
  },
}))

vi.mock('sonner', () => ({
  toast: {
    error: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
  },
}))

const { useDocumentsListController } = await import('./useDocumentsListController')

const library: Library = {
  id: 'library-1',
  workspaceId: 'workspace-1',
  name: 'Handbooks',
  createdAt: '2026-08-01T00:00:00Z',
  includeDocumentHintInMcpAnswers: false,
  ingestionReady: true,
  queryReady: true,
  missingBindingPurposes: [],
}

function documentItem(id: string): DocumentItem {
  return {
    id,
    documentState: 'active',
    fileName: `${id}.pdf`,
    fileType: 'pdf',
    fileSize: 1024,
    uploadedAt: '2026-08-20T09:00:00Z',
    cost: null,
    status: 'ready',
    readiness: 'graph_ready',
  }
}

function listPage(items: DocumentItem[], nextCursor: string | null, snapshotAt: string) {
  return {
    costRollupFreshness: 'current',
    items,
    nextCursor,
    scopePending: false,
    snapshotAt,
  }
}

type ControllerInput = Parameters<typeof useDocumentsListController>[0]

const input: ControllerInput = {
  activeLibrary: library,
  activateListPollGrace: vi.fn(),
  errorMessage: (error: unknown, fallback: string) =>
    error instanceof Error ? error.message : fallback,
  filteredTotal: null,
  hasMorePages: true,
  items: [],
  loadFirstPage: vi.fn(async () => undefined),
  pageSize: 25,
  selectionScope: 'invoice',
  sortBy: 'file_name',
  sortOrder: 'asc',
  indexing: 'graph_gap',
  columnFilters: { status: ['ready'], fileType: null },
  search: 'invoice',
  searchStatus: ['failed'],
  normalizedSearch: 'invoice',
  searchRanges: null,
  snapshotAt: null,
  t: ((key: string) => key) as never,
}

function renderController(overrides: Partial<ControllerInput> = {}) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  })
  const props: ControllerInput = { ...input, ...overrides }
  function Wrapper({ children }: Readonly<{ children: ReactNode }>) {
    return createElement(QueryClientProvider, { client: queryClient }, children)
  }
  const rendered = renderHook(() => useDocumentsListController(props), { wrapper: Wrapper })
  return { ...rendered, queryClient }
}

function selected(result: { current: { selectedIds: Set<string> } }): string[] {
  return [...result.current.selectedIds].sort()
}

describe('useDocumentsListController selection scope', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.list.mockReset()
  })

  it('blocks overlapping commands before render without blocking other rows or clearing a later selection', async () => {
    let finish!: () => void
    mocks.batchCancel.mockReturnValueOnce(
      new Promise<void>((resolve) => (finish = resolve)).then(() => ({
        cancelledCount: 1,
        failedCount: 1,
        results: [
          { documentId: 'b', success: false, jobsCancelled: 0 },
          { documentId: 'a', success: true, jobsCancelled: 1 },
        ],
      })),
    )
    const { result, unmount, queryClient } = renderController()
    try {
      act(() => result.current.setSelectedIds(new Set(['a', 'b'])))
      let first!: Promise<void>
      await act(async () => {
        first = result.current.handleBulkCancel()
        await Promise.all([
          result.current.handleBulkReprocess(),
          result.current.handleBulkDelete(),
          result.current.reprocessDocument('b'),
          result.current.reprocessDocument('c'),
        ])
      })
      expect(mocks.batchCancel).toHaveBeenCalledExactlyOnceWith(['a', 'b'])
      expect(mocks.batchDelete).not.toHaveBeenCalled()
      expect(mocks.batchReprocess).not.toHaveBeenCalled()
      expect(mocks.reprocess).toHaveBeenCalledExactlyOnceWith('c')
      await waitFor(() => expect(result.current.pendingIds).toEqual(new Set(['a', 'b'])))

      act(() => result.current.setSelectedIds(new Set(['b', 'c'])))
      await act(async () => {
        await result.current.handleBulkReprocess()
        finish()
        await first
      })
      expect(mocks.batchReprocess).not.toHaveBeenCalled()
      expect(selected(result)).toEqual(['b', 'c'])
      expect(result.current.batches).toMatchObject([{ kind: 'cancel', completed: 1, failed: 1 }])
      await waitFor(() => expect(result.current.pendingIds.size).toBe(0))
    } finally {
      finish()
      unmount()
      queryClient.clear()
    }
  })

  it('keeps the selection on refusal and permits a deliberate retry', async () => {
    mocks.batchCancel.mockRejectedValueOnce({ status: 409 }).mockResolvedValueOnce({
      cancelledCount: 1,
      failedCount: 0,
      results: [{ documentId: 'a', success: true, jobsCancelled: 0 }],
    })
    const { result, unmount, queryClient } = renderController()
    try {
      act(() => result.current.toggleSelection('a'))
      await act(async () => {
        await Promise.all([result.current.handleBulkCancel(), result.current.handleBulkCancel()])
      })
      expect(mocks.batchCancel).toHaveBeenCalledOnce()
      expect(selected(result)).toEqual(['a'])
      await act(() => result.current.handleBulkCancel())
      expect(mocks.batchCancel).toHaveBeenCalledTimes(2)
      expect(selected(result)).toEqual([])
      expect(result.current.batches).toMatchObject([{ kind: 'cancel', completed: 1, jobs: 0 }])
    } finally {
      unmount()
      queryClient.clear()
    }
  })

  it('keeps refused and missing IDs selected after a partial cancellation', async () => {
    mocks.batchCancel.mockResolvedValueOnce({
      cancelledCount: 1,
      failedCount: 1,
      results: [
        { documentId: 'b', success: true, jobsCancelled: 3 },
        { documentId: 'a', success: false, jobsCancelled: 0, error: 'private' },
      ],
    })
    const { result, unmount, queryClient } = renderController()
    try {
      act(() => result.current.setSelectedIds(new Set(['a', 'b', 'c'])))
      await act(() => result.current.handleBulkCancel())
      expect(selected(result)).toEqual(['a', 'c'])
      expect(result.current.batches).toMatchObject([
        { kind: 'cancel', total: 3, completed: 1, failed: 1, jobs: 3 },
      ])
      expect(input.loadFirstPage).toHaveBeenCalledOnce()
    } finally {
      unmount()
      queryClient.clear()
    }
  })

  it('tracks disjoint acceptances separately and refuses a receipt from another scope', async () => {
    const receipt = { total: 1, libraryId: library.id, workspaceId: library.workspaceId }
    mocks.batchReprocess.mockResolvedValueOnce({ ...receipt, batchOperationId: 'first' })
    mocks.batchDelete
      .mockResolvedValueOnce({ ...receipt, batchOperationId: 'second' })
      .mockResolvedValueOnce({ ...receipt, batchOperationId: 'third', libraryId: 'another' })
    const { result, unmount, queryClient } = renderController()
    try {
      act(() => result.current.toggleSelection('a'))
      await act(() => result.current.handleBulkReprocess())
      act(() => result.current.toggleSelection('b'))
      await act(() => result.current.handleBulkDelete())
      act(() => result.current.toggleSelection('c'))
      await act(() => result.current.handleBulkDelete())
      expect(selected(result)).toEqual(['c'])
      expect(result.current.batches.map(({ id }) => id)).toEqual(['first', 'second'])
      act(() => result.current.dismissBatch('second'))
      expect(result.current.batches.map(({ id }) => id)).toEqual(['first'])
    } finally {
      unmount()
      queryClient.clear()
    }
  })

  it('stops collecting pages when the user replaces the selection', async () => {
    let finish!: (page: ReturnType<typeof listPage>) => void
    mocks.list.mockReturnValueOnce(new Promise((resolve) => (finish = resolve)))
    const { result, unmount, queryClient } = renderController()
    try {
      act(() => result.current.toggleSelection('a'))
      let pending!: Promise<void>
      act(() => {
        pending = result.current.selectAllMatching()
      })
      act(() => {
        result.current.clearSelection()
        result.current.toggleSelection('b')
      })
      expect(mocks.list.mock.calls[0]?.[1].aborted).toBe(true)
      await act(async () => {
        finish(listPage([documentItem('c')], 'next', '2026-11-18T00:00:00Z'))
        await pending
      })
      expect(mocks.list).toHaveBeenCalledOnce()
      expect(selected(result)).toEqual(['b'])
      expect(result.current.expandingSelection).toBe(false)
    } finally {
      unmount()
      queryClient.clear()
    }
  })

  it('selects every matching page by walking the same filter, search and sort scope', async () => {
    mocks.list
      .mockResolvedValueOnce(
        listPage(
          [documentItem('doc-a'), documentItem('doc-b')],
          'cursor-2',
          '2026-11-18T00:00:00Z',
        ),
      )
      .mockResolvedValueOnce(listPage([documentItem('doc-c')], null, '2026-11-18T00:05:00Z'))

    const { result, unmount, queryClient } = renderController()
    try {
      await act(async () => {
        await result.current.selectAllMatching()
      })

      expect(mocks.list).toHaveBeenCalledTimes(2)
      // Absent scopes stay absent on the wire instead of travelling as empty
      // values, and the walk counts no total it does not display.
      expect(mocks.list.mock.calls[0]?.[0]).toEqual({
        libraryId: 'library-1',
        limit: 25,
        sortBy: 'file_name',
        sortOrder: 'asc',
        includeTotal: false,
        search: 'invoice',
        searchStatus: ['failed'],
        normalizedSearch: 'invoice',
        columnFilters: { status: ['ready'], fileType: null },
        indexing: 'graph_gap',
      })
      // The second page reuses the snapshot captured by the first one, so both
      // pages describe the same read.
      expect(mocks.list.mock.calls[1]?.[0]).toEqual({
        libraryId: 'library-1',
        limit: 25,
        sortBy: 'file_name',
        sortOrder: 'asc',
        includeTotal: false,
        cursor: 'cursor-2',
        search: 'invoice',
        searchStatus: ['failed'],
        normalizedSearch: 'invoice',
        snapshotAt: '2026-11-18T00:00:00Z',
        columnFilters: { status: ['ready'], fileType: null },
        indexing: 'graph_gap',
      })
      expect(selected(result)).toEqual(['doc-a', 'doc-b', 'doc-c'])
      expect(result.current.expandingSelection).toBe(false)
    } finally {
      unmount()
      queryClient.clear()
    }
  })

  it('applies the header checkbox and Escape to the rows on screen, not to another page', () => {
    const { result, unmount, queryClient } = renderController()
    const visible = [documentItem('doc-a'), documentItem('doc-b')]
    try {
      act(() => {
        result.current.toggleSelection('doc-on-other-page')
      })
      act(() => {
        result.current.toggleAllVisible(true, visible)
      })
      expect(selected(result)).toEqual(['doc-a', 'doc-b', 'doc-on-other-page'])

      act(() => {
        result.current.toggleAllVisible(false, visible)
      })
      expect(selected(result)).toEqual(['doc-on-other-page'])

      act(() => {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      })
      expect(selected(result)).toEqual([])
    } finally {
      unmount()
      queryClient.clear()
    }
  })
})
