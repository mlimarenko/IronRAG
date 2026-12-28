import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, renderHook, waitFor } from '@testing-library/react'
import { createElement, type ReactNode } from 'react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { queries, type DocumentListPageResponse } from '@/shared/api'
import { Content, type ListContentDocumentsData } from '@/shared/api/generated'
import documentGridItems from '@/shared/api/mocks/fixtures/document-grid'
import i18n from '@/shared/i18n'
import { useDocumentsPageUrlState, type PageSizeOption } from './documentsPageState'
import { useDocumentsQueries } from './useDocumentsQueries'

afterEach(() => vi.restoreAllMocks())

const snapshot = '2026-10-01T12:00:00Z'
const fixture = documentGridItems()
const rows = Array.from({ length: 100 }, (_, index) => ({
  ...fixture[index % fixture.length]!,
  id: `doc-${String(index).padStart(3, '0')}`,
  fileName: `Document ${String(index).padStart(2, '0')}.txt`,
  externalKey: `key-${index}`,
}))

function cursorOffset(cursor: string | undefined): number {
  return Number(cursor?.split('@')[1] ?? 0)
}

function pageAt(query: ListContentDocumentsData['query']): DocumentListPageResponse {
  const start = cursorOffset(query?.cursor)
  const limit = query?.limit ?? 25
  const end = start + limit
  return {
    items: rows.slice(start, end),
    snapshotAt: snapshot,
    totalCount: rows.length,
    ...(end < rows.length ? { nextCursor: `v1@${end}` } : {}),
    scopePending: false,
    costRollupFreshness: 'current',
  }
}

function mount(
  controller: (
    query: ListContentDocumentsData['query'],
  ) => DocumentListPageResponse | Promise<DocumentListPageResponse>,
  pageSize: PageSizeOption = 25,
) {
  const listOptions = queries.listContentDocumentsOptions
  const listSpy = vi
    .spyOn(queries, 'listContentDocumentsOptions')
    .mockImplementation((options) => ({
      ...listOptions(options),
      queryFn: async () => controller(options.query),
    }))
  const intervalSpy = vi
    .spyOn(Content, 'listContentDocuments')
    .mockImplementation(async (options) => ({ data: pageAt(options.query) }) as never)
  vi.spyOn(globalThis, 'fetch').mockImplementation(async () => Response.json({ items: [] }))
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const wrapper = ({ children }: Readonly<{ children: ReactNode }>) =>
    createElement(
      QueryClientProvider,
      { client },
      createElement(MemoryRouter, { initialEntries: ['/'] }, children),
    )
  const view = renderHook(
    ({ renderedId }: { renderedId?: string } = {}) => {
      const url = useDocumentsPageUrlState({
        libraryId: 'library-one',
        tableState: {
          pageSize,
          sort: { key: 'uploaded_at', direction: 'desc' },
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
        selectedDocumentId: renderedId ?? url.selectedDocumentId,
        t: i18n.t,
      })
      return { documents, url }
    },
    { wrapper },
  )
  return { ...view, client, intervalSpy, listSpy }
}

describe('document neighbor navigation', () => {
  it('moves through same-page neighbors and crosses a confirmed next cursor', async () => {
    const { result, listSpy, client, unmount } = mount(pageAt)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(25)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      act(() => result.current.documents.selectDoc(result.current.documents.items[0]!))
      expect(result.current.documents.documentNavigation.previous).toEqual({
        status: 'unavailable',
      })
      expect(result.current.documents.documentNavigation.next).toEqual({
        status: 'available',
        document: expect.objectContaining({ id: rows[1]!.id }),
      })

      act(() => result.current.documents.documentNavigation.goToNext())
      await waitFor(() => expect(result.current.documents.selectedDoc?.id).toBe(rows[1]!.id))

      act(() => result.current.documents.selectDoc(result.current.documents.items[24]!))
      expect(result.current.documents.documentNavigation.next).toEqual({
        status: 'available',
        document: null,
      })
      act(() => result.current.documents.documentNavigation.goToNext())

      await waitFor(() => {
        expect(result.current.documents.selectedDoc?.id).toBe(rows[25]!.id)
        expect(result.current.documents.pagination.currentPageNumber).toBe(2)
      })
      expect(listSpy.mock.calls.some(([options]) => options.query?.cursor === 'v1@25')).toBe(true)
      expect(result.current.url.selectedDocumentId).toBe(rows[25]!.id)
    } finally {
      unmount()
      client.clear()
    }
  })

  it('does not request a neighbor without a confirmed continuation', async () => {
    const lastPage: DocumentListPageResponse = {
      items: rows.slice(0, 2),
      snapshotAt: snapshot,
      totalCount: 2,
      scopePending: false,
      costRollupFreshness: 'current',
    }
    const { result, listSpy, intervalSpy, client, unmount } = mount(() => lastPage)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(2)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      act(() => result.current.documents.selectDoc(result.current.documents.items[1]!))
      expect(result.current.documents.documentNavigation.next).toEqual({
        status: 'unavailable',
      })
      const listCalls = listSpy.mock.calls.length
      act(() => result.current.documents.documentNavigation.goToNext())
      expect(listSpy).toHaveBeenCalledTimes(listCalls)
      expect(intervalSpy).not.toHaveBeenCalled()
      expect(result.current.documents.selectedDoc?.id).toBe(rows[1]!.id)
      expect(result.current.documents.pagination.currentPageNumber).toBe(1)
    } finally {
      unmount()
      client.clear()
    }
  })

  it('crosses back to the last document of the previous page', async () => {
    const { result, client, unmount } = mount(pageAt)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(25)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      act(() => result.current.documents.pagination.goToNextPage())
      await waitFor(() => {
        expect(result.current.documents.pagination.currentPageNumber).toBe(2)
        expect(result.current.documents.items[0]?.id).toBe(rows[25]!.id)
      })
      act(() => result.current.documents.selectDoc(result.current.documents.items[0]!))
      expect(result.current.documents.documentNavigation.previous).toEqual({
        status: 'available',
        document: null,
      })

      act(() => result.current.documents.documentNavigation.goToPrevious())
      await waitFor(() => {
        expect(result.current.documents.selectedDoc?.id).toBe(rows[24]!.id)
        expect(result.current.documents.pagination.currentPageNumber).toBe(1)
      })
      expect(result.current.url.selectedDocumentId).toBe(rows[24]!.id)
    } finally {
      unmount()
      client.clear()
    }
  })

  it('closes the visible neighbor before the router commits its document ID', async () => {
    const { result, rerender, client, unmount } = mount((query) => {
      const page = pageAt(query)
      return query?.ids ? { ...page, items: rows.filter((row) => row.id === query.ids) } : page
    })
    try {
      await waitFor(() => expect(result.current.documents.items).toHaveLength(25))
      act(() => result.current.documents.pagination.goToNextPage())
      await waitFor(() => expect(result.current.documents.items[0]?.id).toBe(rows[25]!.id))
      act(() => result.current.documents.selectDoc(result.current.documents.items[0]!))
      rerender({ renderedId: rows[25]!.id })
      act(() => result.current.documents.documentNavigation.goToPrevious())
      await waitFor(() => expect(result.current.documents.selectedDoc?.id).toBe(rows[24]!.id))
      expect(result.current.url.selectedDocumentId).toBe(rows[24]!.id)

      act(result.current.documents.clearSelectedDoc)
      // The old route must not reopen its off-page document and steal row focus.
      expect(result.current.documents.selectedDoc?.id).toBe(rows[24]!.id)
      rerender({})
      expect(result.current.url.selectedDocumentId).toBeNull()
      expect(result.current.documents.selectedDoc).toBeNull()
      expect(result.current.documents.pagination.currentPageNumber).toBe(1)

      act(() => result.current.url.updateSearchParamState({ documentId: rows[25]!.id }))
      await waitFor(() => expect(result.current.documents.selectedDoc?.id).toBe(rows[25]!.id))
    } finally {
      unmount()
      client.clear()
    }
  })

  it('rebuilds a skipped previous page cursor from a stored anchor', async () => {
    const { result, intervalSpy, client, unmount } = mount(pageAt)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(25)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      act(() => result.current.documents.pagination.goToPage(4))
      await waitFor(() => {
        expect(result.current.documents.pagination.currentPageNumber).toBe(4)
        expect(result.current.documents.items[0]?.id).toBe(rows[75]!.id)
      })
      act(() => result.current.documents.selectDoc(result.current.documents.items[0]!))
      expect(result.current.documents.documentNavigation.previous.status).toBe('available')

      act(() => result.current.documents.documentNavigation.goToPrevious())
      await waitFor(() => {
        expect(result.current.documents.selectedDoc?.id).toBe(rows[74]!.id)
        expect(result.current.documents.pagination.currentPageNumber).toBe(3)
      })
      expect(
        intervalSpy.mock.calls.some(
          ([options]) =>
            options.query?.cursor === 'v1@25' &&
            options.query?.limit === 25 &&
            options.query?.includeTotal === false,
        ),
      ).toBe(true)
    } finally {
      unmount()
      client.clear()
    }
  })

  it('ignores a late page result after the selection moved elsewhere', async () => {
    let finishPageTwo!: (page: DocumentListPageResponse) => void
    let requestedPageTwo = false
    const clientController = (query: ListContentDocumentsData['query']) => {
      if (query?.cursor === 'v1@25') {
        requestedPageTwo = true
        return new Promise<DocumentListPageResponse>((resolve) => {
          finishPageTwo = resolve
        })
      }
      return pageAt(query)
    }
    const { result, client, unmount } = mount(clientController)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(25)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      const lastOnPage = result.current.documents.items[24]!
      const firstOnPage = result.current.documents.items[0]!
      act(() => result.current.documents.selectDoc(lastOnPage))
      act(() => result.current.documents.documentNavigation.goToNext())
      await waitFor(() => expect(requestedPageTwo).toBe(true))

      act(() => result.current.documents.selectDoc(firstOnPage))
      await waitFor(() => expect(result.current.documents.selectedDoc?.id).toBe(firstOnPage.id))
      await act(async () => {
        finishPageTwo({
          items: rows.slice(25, 50),
          snapshotAt: snapshot,
          totalCount: rows.length,
          nextCursor: 'v1@50',
          scopePending: false,
          costRollupFreshness: 'current',
        })
      })
      await waitFor(() => expect(result.current.documents.documentNavigation.pending).toBeNull())
      expect(result.current.documents.selectedDoc?.id).toBe(firstOnPage.id)
      expect(result.current.documents.documentNavigation.error).toBeNull()
    } finally {
      unmount()
      client.clear()
    }
  })

  it('retries a failed adjacent page load without inventing a cursor', async () => {
    let attempts = 0
    const controller = (query: ListContentDocumentsData['query']) => {
      if (query?.cursor === 'v1@25') {
        attempts += 1
        if (attempts === 1) return Promise.reject(new Error('offline'))
      }
      return pageAt(query)
    }
    const { result, client, unmount } = mount(controller)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(25)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      const lastOnPage = result.current.documents.items[24]!
      act(() => result.current.documents.selectDoc(lastOnPage))
      act(() => result.current.documents.documentNavigation.goToNext())
      await waitFor(() =>
        expect(result.current.documents.documentNavigation.error).toBe(
          i18n.t('documents.adjacentDocumentFailed'),
        ),
      )
      expect(result.current.documents.documentNavigation.next).toEqual({ status: 'error' })
      expect(result.current.documents.pagination.currentPageNumber).toBe(1)
      expect(result.current.documents.selectedDoc?.id).toBe(lastOnPage.id)

      act(() => result.current.documents.documentNavigation.goToNext())
      await waitFor(() => {
        expect(result.current.documents.selectedDoc?.id).toBe(rows[25]!.id)
        expect(result.current.documents.pagination.currentPageNumber).toBe(2)
      })
      expect(attempts).toBeGreaterThanOrEqual(2)
      expect(result.current.documents.documentNavigation.error).toBeNull()
    } finally {
      unmount()
      client.clear()
    }
  })

  it('cancels an in-flight neighbor transition when the draft guard asks', async () => {
    let finishPageTwo!: (page: DocumentListPageResponse) => void
    let requestedPageTwo = false
    const controller = (query: ListContentDocumentsData['query']) => {
      if (query?.cursor === 'v1@25') {
        requestedPageTwo = true
        return new Promise<DocumentListPageResponse>((resolve) => {
          finishPageTwo = resolve
        })
      }
      return pageAt(query)
    }
    const { result, client, unmount } = mount(controller)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(25)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      const lastOnPage = result.current.documents.items[24]!
      act(() => result.current.documents.selectDoc(lastOnPage))
      act(() => result.current.documents.documentNavigation.goToNext())
      await waitFor(() => expect(requestedPageTwo).toBe(true))
      expect(result.current.documents.documentNavigation.pending).toBe('next')

      act(() => result.current.documents.documentNavigation.cancelPending())
      expect(result.current.documents.documentNavigation.pending).toBeNull()
      await act(async () => {
        finishPageTwo({
          items: rows.slice(25, 50),
          snapshotAt: snapshot,
          totalCount: rows.length,
          nextCursor: 'v1@50',
          scopePending: false,
          costRollupFreshness: 'current',
        })
      })
      await waitFor(() => expect(result.current.documents.documentNavigation.pending).toBeNull())
      expect(result.current.documents.selectedDoc?.id).toBe(lastOnPage.id)
      expect(result.current.documents.pagination.currentPageNumber).toBe(1)
      expect(result.current.documents.documentNavigation.error).toBeNull()
    } finally {
      unmount()
      client.clear()
    }
  })

  it('resets a failed neighbor after manual pagination and refuses retry without a selected row', async () => {
    let nextAttempts = 0
    const requestedCursors: Array<string | undefined> = []
    const controller = (query: ListContentDocumentsData['query']) => {
      requestedCursors.push(query?.cursor)
      if (query?.cursor === 'v1@25') {
        nextAttempts += 1
        if (nextAttempts === 1) return Promise.reject(new Error('offline'))
      }
      return pageAt(query)
    }
    const { result, client, unmount } = mount(controller)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(25)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      const lastOnPage = result.current.documents.items[24]!
      act(() => result.current.documents.selectDoc(lastOnPage))
      act(() => result.current.documents.documentNavigation.goToNext())
      await waitFor(() =>
        expect(result.current.documents.documentNavigation.error).toBe(
          i18n.t('documents.adjacentDocumentFailed'),
        ),
      )

      act(() => result.current.documents.pagination.goToNextPage())
      await waitFor(() => {
        expect(result.current.documents.pagination.currentPageNumber).toBe(2)
        expect(result.current.documents.items[0]?.id).toBe(rows[25]!.id)
      })
      expect(result.current.documents.documentNavigation.error).toBeNull()
      expect(result.current.documents.documentNavigation.next).toEqual({ status: 'unavailable' })
      expect(result.current.documents.documentNavigation.previous).toEqual({
        status: 'unavailable',
      })

      const attemptsBeforeRetry = nextAttempts
      const pageThreeRequests = requestedCursors.filter((cursor) => cursor === 'v1@50').length
      act(() => result.current.documents.documentNavigation.goToNext())
      expect(nextAttempts).toBe(attemptsBeforeRetry)
      expect(requestedCursors.filter((cursor) => cursor === 'v1@50')).toHaveLength(
        pageThreeRequests,
      )

      act(() => result.current.documents.selectDoc(result.current.documents.items[0]!))
      expect(result.current.documents.documentNavigation.next).toEqual({
        status: 'available',
        document: expect.objectContaining({ id: rows[26]!.id }),
      })
    } finally {
      unmount()
      client.clear()
    }
  })

  it('does not carry a failed neighbor result to the next selected document', async () => {
    const controller = (query: ListContentDocumentsData['query']) => {
      if (query?.cursor === 'v1@25') return Promise.reject(new Error('failed'))
      return pageAt(query)
    }
    const { result, client, unmount } = mount(controller)
    try {
      await waitFor(() => {
        expect(result.current.documents.items).toHaveLength(25)
        expect(result.current.documents.isScopePending).toBe(false)
      })
      const lastOnPage = result.current.documents.items[24]!
      const firstOnPage = result.current.documents.items[0]!
      act(() => result.current.documents.selectDoc(lastOnPage))
      act(() => result.current.documents.documentNavigation.goToNext())
      await waitFor(() =>
        expect(result.current.documents.documentNavigation.error).toBe(
          i18n.t('documents.adjacentDocumentFailed'),
        ),
      )

      act(() => result.current.documents.selectDoc(firstOnPage))
      await waitFor(() => expect(result.current.documents.selectedDoc?.id).toBe(firstOnPage.id))
      expect(result.current.documents.documentNavigation.error).toBeNull()
    } finally {
      unmount()
      client.clear()
    }
  })
})
