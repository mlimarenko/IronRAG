import { act, renderHook, waitFor } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode, useLayoutEffect } from 'react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { ApiError, queries, type DocumentListPageResponse } from '@/shared/api'
import { Content, type ListContentDocumentsData } from '@/shared/api/generated'
import documentGridItems from '@/shared/api/mocks/fixtures/document-grid'
import i18n from '@/shared/i18n'
import { useDocumentsPageUrlState, type PageSizeOption } from './documentsPageState'
import { useDocumentsQueries } from './useDocumentsQueries'

afterEach(() => vi.restoreAllMocks())

const snapshot = '2026-10-01T12:00:00Z'

function mount(
  controller: (query?: ListContentDocumentsData['query']) => DocumentListPageResponse,
  sortKey: 'cost' | 'uploaded_at' = 'cost',
  pinnedSnapshot?: string,
  pageSize: PageSizeOption = 50,
) {
  const listOptions = queries.listContentDocumentsOptions
  const listSpy = vi
    .spyOn(queries, 'listContentDocumentsOptions')
    .mockImplementation((options) => ({
      ...listOptions(options),
      queryFn: async () => controller(options.query),
    }))
  // Only the list endpoint is exercised; the other queries the hook mounts
  // answer an empty body so they never throw.
  vi.spyOn(globalThis, 'fetch').mockImplementation(async () => Response.json({ items: [] }))
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const initialEntry = pinnedSnapshot
    ? `/?${new URLSearchParams({ snapshotAt: pinnedSnapshot })}`
    : '/'
  const wrapper = ({ children }: Readonly<{ children: ReactNode }>) =>
    createElement(
      QueryClientProvider,
      { client },
      createElement(MemoryRouter, { initialEntries: [initialEntry] }, children),
    )
  const ready: boolean[] = []
  const hook = renderHook(
    () => {
      const url = useDocumentsPageUrlState({
        libraryId: 'library-one',
        tableState: {
          pageSize,
          sort: { key: sortKey, direction: 'desc' },
        },
        setTableState: vi.fn(),
      })
      const documents = useDocumentsQueries({
        activeLibrary: {
          id: 'library-one',
          workspaceId: 'workspace',
          name: 'library-one',
          createdAt: snapshot,
          includeDocumentHintInMcpAnswers: false,
          ingestionReady: true,
          queryReady: true,
          missingBindingPurposes: [],
        },
        activeWorkspace: null,
        webTabActive: false,
        locale: 'en',
        ...url,
        t: i18n.t,
      })
      useLayoutEffect(() => {
        ready.push(!documents.isLoading && !documents.isScopePending)
      })
      return documents
    },
    { wrapper },
  )
  return { ...hook, client, listSpy, ready }
}

const reconciling: DocumentListPageResponse = {
  items: [],
  snapshotAt: snapshot,
  totalCount: null,
  scopePending: true,
  costRollupFreshness: 'reconciling',
}

const currentEmpty: DocumentListPageResponse = {
  items: [],
  snapshotAt: snapshot,
  totalCount: 0,
  scopePending: false,
  costRollupFreshness: 'current',
}

it('does not unmount the first selectable rows while pinning the server snapshot', async () => {
  const page = { ...currentEmpty, items: documentGridItems().slice(0, 1), totalCount: 1 }
  const { result, ready, listSpy } = mount(() => page, 'uploaded_at')
  await waitFor(() => {
    expect(listSpy.mock.lastCall?.[0].query?.snapshotAt).toBe(snapshot)
    expect(result.current.items).toHaveLength(1)
    expect(result.current.isScopePending).toBe(false)
  })
  expect(ready).toContain(true)
  expect(ready.slice(ready.indexOf(true))).not.toContain(false)
})

it('shows an actionable conflict or the localized fallback, never server diagnostics', () => {
  const { result } = mount(() => currentEmpty, 'uploaded_at', snapshot)
  const message = result.current.errorMessage
  const busy = new ApiError(409, { code: 'conflicting_mutation', detail: 'private' })
  expect(message(busy, 'fallback')).toBe(i18n.t('documents.mutationConflict'))
  expect(message(new ApiError(409, { detail: 'private' }), 'fallback')).toBe('fallback')
  expect(message(new Error('private'), 'fallback')).toBe('fallback')
})

it('does not close a different inspector when the previous delete settles', async () => {
  const page = { ...currentEmpty, items: documentGridItems().slice(0, 2), totalCount: 2 }
  const { result } = mount(() => page, 'uploaded_at', snapshot)
  await waitFor(() => expect(result.current.items).toHaveLength(2))
  const [first, second] = result.current.items
  act(() => result.current.selectDoc(first!))
  const closeFirst = result.current.clearSelectedDoc
  act(() => result.current.selectDoc(second!))
  act(closeFirst)
  expect(result.current.selectedDoc?.id).toBe(second!.id)
  act(result.current.clearSelectedDoc)
  expect(result.current.selectedDoc).toBeNull()
})

describe('cost-dependent list pending vs empty', () => {
  it('restarts a pending cost cursor chain without resetting the pinned clock', async () => {
    let page: DocumentListPageResponse = {
      ...currentEmpty,
      totalCount: 100,
      nextCursor: 'page-two',
    }
    const { result, client, listSpy } = mount(() => page, 'cost', snapshot)
    await waitFor(() => expect(result.current.pagination.canGoNext).toBe(true))
    act(() => result.current.pagination.goToNextPage())
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(2))
    page = reconciling
    await act(async () => {
      await client.invalidateQueries()
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(1))
    expect(result.current.isScopePending).toBe(true)
    expect(result.current.snapshotAt).toBe(snapshot)
    page = currentEmpty
    await act(async () => {
      await client.invalidateQueries()
    })
    await waitFor(() => expect(result.current.isScopePending).toBe(false))
    expect(result.current.pagination.currentPageNumber).toBe(1)
    const lastPageQuery = listSpy.mock.calls
      .filter(([options]) => options.query?.limit === 50)
      .at(-1)![0].query!
    expect(lastPageQuery.cursor).toBeUndefined()
    expect(lastPageQuery.snapshotAt).toBe(snapshot)
  })
  it('keeps metadata scope counts available while only the cost rollup reconciles', async () => {
    const { result } = mount(
      () => ({ ...reconciling, scopePending: false, totalCount: 7 }),
      'uploaded_at',
    )
    // Snapshot adoption can briefly keep the reconciling page as placeholder data.
    await waitFor(() => {
      expect(result.current.costReconciling).toBe(true)
      expect(result.current.isScopePending).toBe(false)
      expect(result.current.filteredTotal).toBe(7)
    })
  })
  it('marks a reconciling cost sort pending instead of claiming no documents match', async () => {
    const { result } = mount(() => reconciling)
    await waitFor(() => expect(result.current.costReconciling).toBe(true))
    expect(result.current.isScopePending).toBe(true)
  })

  it('treats a current empty cost page as a real empty result', async () => {
    const { result } = mount(() => currentEmpty, 'cost', snapshot)
    await waitFor(() => {
      expect(result.current.isLoading).toBe(false)
      expect(result.current.filteredTotal).toBe(0)
    })
    expect(result.current.costReconciling).toBe(false)
    expect(result.current.isScopePending).toBe(false)
    expect(result.current.items).toHaveLength(0)
  })
})

describe('document page navigation', () => {
  const pageResponse = (
    total: number,
    version: string,
    offset: number,
    limit: number,
  ): DocumentListPageResponse => ({
    items: [],
    snapshotAt: snapshot,
    totalCount: total,
    nextCursor: offset + limit < total ? `${version}@${offset + limit}` : null,
    scopePending: false,
    costRollupFreshness: 'current',
  })
  const cursorOffset = (cursor: string | null | undefined): number =>
    Number(cursor?.split('@')[1] ?? 0)
  const controllerFor =
    (state: { total: number; version: string }) =>
    (query?: ListContentDocumentsData['query']): DocumentListPageResponse =>
      pageResponse(state.total, state.version, cursorOffset(query?.cursor), query?.limit ?? 200)
  const intervalMock = (state: { total: number; version: string }) =>
    vi.spyOn(Content, 'listContentDocuments').mockImplementation(
      async (options) =>
        ({
          data: pageResponse(
            state.total,
            state.version,
            cursorOffset(options.query?.cursor),
            options.query?.limit ?? 50,
          ),
        }) as never,
    )

  it('jumps from page 1 to page 6 with one bounded span read and back', async () => {
    const state = { total: 1158, version: 'v1' }
    const intervalSpy = intervalMock(state)
    const { result, listSpy } = mount(controllerFor(state), 'uploaded_at', snapshot, 200)
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))
    expect(result.current.pagination.pageTargets).toEqual([1, 2, 3, 4, 5, 6])

    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(6))

    expect(intervalSpy).toHaveBeenCalledOnce()
    const jump = intervalSpy.mock.calls[0]![0].query
    expect(jump?.includeTotal).toBe(false)
    expect(jump?.snapshotAt).toBe(snapshot)
    expect(jump?.limit).toBeLessThanOrEqual(1000)
    expect(jump?.limit).toBeGreaterThan(0)
    expect(jump?.cursor === undefined || jump?.cursor === 'v1@200').toBe(true)
    expect(
      listSpy.mock.calls.some(
        ([options]) => options.query?.limit === 200 && options.query?.cursor === 'v1@1000',
      ),
    ).toBe(true)

    await act(async () => {
      result.current.pagination.goToPage(1)
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(1))
    expect(intervalSpy).toHaveBeenCalledOnce()
  })

  it('rechecks a distant page after returning to an unchanged first page and total', async () => {
    const state = { total: 1158, version: 'v1' }
    const interval = intervalMock(state)
    const { result, listSpy } = mount(controllerFor(state), 'uploaded_at', snapshot, 200)
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))
    await act(async () => result.current.pagination.goToPage(6))
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(6))
    await act(async () => result.current.pagination.goToPage(1))
    await waitFor(() => expect(result.current.pagination.canGoNext).toBe(true))

    // Rows moved after the first 200. Only the interval's last key changed.
    interval.mockResolvedValueOnce({
      data: { ...pageResponse(1158, 'v1', 200, 800), nextCursor: 'moved@1000' },
    } as never)
    await act(async () => result.current.pagination.goToPage(6))
    expect(interval).toHaveBeenCalledTimes(2)
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(6))
    expect(listSpy.mock.calls.some(([options]) => options.query?.cursor === 'moved@1000')).toBe(
      true,
    )
    expect(result.current.pagination.canGoNext).toBe(false)
  })

  it('drops dependent cursors when the total boundary changes', async () => {
    const state = { total: 1158, version: 'v1' }
    const intervalSpy = intervalMock(state)
    const { result, client, listSpy } = mount(controllerFor(state), 'uploaded_at', snapshot, 200)
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))
    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(6))
    expect(listSpy.mock.calls.some(([options]) => options.query?.cursor === 'v1@1000')).toBe(true)

    state.total = 1358
    state.version = 'v2'
    await act(async () => {
      await client.invalidateQueries()
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(1))
    await waitFor(() =>
      expect(
        listSpy.mock.calls.some(
          ([options]) => options.query?.limit === 200 && options.query?.cursor === undefined,
        ),
      ).toBe(true),
    )
    await waitFor(() => expect(result.current.pagination.canGoNext).toBe(true))

    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(6))
    expect(intervalSpy).toHaveBeenCalledTimes(2)
    const freshJump = intervalSpy.mock.calls[1]![0].query
    expect(freshJump?.cursor).toBe('v2@200')
    const lastThousand = listSpy.mock.calls
      .filter(([options]) => options.query?.cursor?.endsWith('@1000'))
      .at(-1)?.[0].query
    expect(lastThousand?.cursor).toBe('v2@1000')
  })

  it('offers the next page only when this page supplied a continuation', async () => {
    const { result } = mount(
      () => ({ ...currentEmpty, totalCount: 1158, nextCursor: null }),
      'uploaded_at',
      snapshot,
      200,
    )
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))
    expect(result.current.pagination.canGoNext).toBe(false)
  })

  it('keeps the current page and retries after a failed interval', async () => {
    const state = { total: 1158, version: 'v1' }
    let attempts = 0
    vi.spyOn(Content, 'listContentDocuments').mockImplementation(async (options) => {
      attempts += 1
      if (attempts === 1) throw new ApiError(503, { detail: 'unavailable' })
      return {
        data: pageResponse(
          state.total,
          state.version,
          cursorOffset(options.query?.cursor),
          options.query?.limit ?? 50,
        ),
      } as never
    })
    const { result } = mount(controllerFor(state), 'uploaded_at', snapshot, 200)
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))
    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() =>
      expect(result.current.pagination.paginationError).toBe(i18n.t('documents.paginationFailed')),
    )
    expect(result.current.pagination.currentPageNumber).toBe(1)

    await act(async () => {
      result.current.pagination.retryPagination()
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(6))
    expect(result.current.pagination.paginationError).toBeNull()
  })

  it.each(['invalid cursor', 'no continuation'])('resets a page 6 jump on %s', async (reason) => {
    const state = { total: 1158, version: 'v1' }
    const interval = intervalMock(state)
    const { result } = mount(controllerFor(state), 'uploaded_at', snapshot, 200)
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))
    await act(async () => {
      result.current.pagination.goToPage(2)
    })
    await waitFor(() => {
      expect(result.current.pagination.currentPageNumber).toBe(2)
      expect(result.current.isScopePending).toBe(false)
    })

    interval.mockClear()
    if (reason === 'invalid cursor') {
      interval.mockRejectedValueOnce(new ApiError(400, { detail: 'invalid cursor' }))
    } else {
      interval.mockResolvedValueOnce({
        data: { ...pageResponse(1158, 'v1', 0, 200), nextCursor: null },
      } as never)
    }

    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(1))
    expect(interval).toHaveBeenCalledOnce()
    const jump = interval.mock.calls[0]![0].query
    expect(cursorOffset(jump?.cursor) + (jump?.limit ?? 0)).toBe(1000)
    expect(result.current.pagination.paginationError).toBeNull()
  })

  it('lets page 2 overtake a slow page 6 and does not revive page 6', async () => {
    const pending: Array<{
      resolve: (value: { data: DocumentListPageResponse }) => void
    }> = []
    vi.spyOn(Content, 'listContentDocuments').mockImplementation(
      () =>
        new Promise((resolve) => {
          pending.push({ resolve })
        }) as never,
    )
    const state = { total: 1158, version: 'v1' }
    const { result, listSpy } = mount(controllerFor(state), 'uploaded_at', snapshot, 200)
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))

    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() => expect(pending).toHaveLength(1))
    await act(async () => {
      result.current.pagination.goToPage(2)
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(2))

    await act(async () => {
      pending[0]!.resolve({ data: pageResponse(1158, 'v1', 1000, 200) })
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(2))
    expect(listSpy.mock.calls.some(([options]) => options.query?.cursor === 'v1@1000')).toBe(false)
  })

  it('aborts a pending jump when the list is refreshed', async () => {
    const pending: Array<{
      resolve: (value: { data: DocumentListPageResponse }) => void
    }> = []
    vi.spyOn(Content, 'listContentDocuments').mockImplementation(
      () =>
        new Promise((resolve) => {
          pending.push({ resolve })
        }) as never,
    )
    const state = { total: 1158, version: 'v1' }
    const { result, listSpy } = mount(controllerFor(state), 'uploaded_at', snapshot, 200)
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))

    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() => expect(pending).toHaveLength(1))
    await act(async () => {
      await result.current.loadFirstPage()
    })

    await act(async () => {
      pending[0]!.resolve({ data: pageResponse(1158, 'v1', 1000, 200) })
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(1))
    expect(listSpy.mock.calls.some(([options]) => options.query?.cursor === 'v1@1000')).toBe(false)
  })

  it('ignores an older page 6 result after page 2 and a second page 6', async () => {
    const pending: Array<{
      resolve: (value: { data: DocumentListPageResponse }) => void
    }> = []
    vi.spyOn(Content, 'listContentDocuments').mockImplementation(
      () =>
        new Promise((resolve) => {
          pending.push({ resolve })
        }) as never,
    )
    const state = { total: 1158, version: 'v1' }
    const { result, listSpy } = mount(controllerFor(state), 'uploaded_at', snapshot, 200)
    await waitFor(() => expect(result.current.pagination.totalPages).toBe(6))

    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() => expect(pending).toHaveLength(1))
    await act(async () => {
      result.current.pagination.goToPage(2)
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(2))
    await act(async () => {
      result.current.pagination.goToPage(6)
    })
    await waitFor(() => expect(pending).toHaveLength(2))

    pending[0]!.resolve({
      data: { ...pageResponse(1158, 'v1', 1000, 200), nextCursor: 'stale@1000' },
    })
    pending[1]!.resolve({
      data: { ...pageResponse(1158, 'v1', 1000, 200), nextCursor: 'fresh@1000' },
    })
    await waitFor(() => expect(result.current.pagination.currentPageNumber).toBe(6))
    expect(listSpy.mock.calls.some(([options]) => options.query?.cursor === 'fresh@1000')).toBe(
      true,
    )
    expect(listSpy.mock.calls.some(([options]) => options.query?.cursor === 'stale@1000')).toBe(
      false,
    )
  })
})
