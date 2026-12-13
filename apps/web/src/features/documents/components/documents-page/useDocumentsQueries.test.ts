import { act, renderHook, waitFor } from '@testing-library/react'
import {
  keepPreviousData,
  QueryClient,
  QueryClientProvider,
  QueryObserver,
} from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { queries, type DocumentListPageResponse } from '@/shared/api'
import { ApiError, createAppQueryClient } from '@/shared/api/runtime'
import i18n from '@/shared/i18n'
import type { DocumentItem } from '@/shared/types'
import { useDocumentsPageUrlState } from './documentsPageState'
import {
  buildDocumentListQuery,
  costSummaryPollInterval,
  useDocumentsQueries,
} from './useDocumentsQueries'
import { useInspectorQueries } from './useInspectorQueries'

afterEach(() => vi.restoreAllMocks())

describe('inspector revision metadata', () => {
  it('shows only metadata from the visible detail of the selected document', async () => {
    const row: DocumentItem = {
      id: 'doc-1',
      documentState: 'active',
      status: 'failed',
      readiness: 'failed',
      uploadedAt: '2026-10-01T12:00:00Z',
      cost: null,
      fileName: 'previous.txt',
      fileType: 'text/plain',
      fileSize: 10,
    }
    const detail = {
      document: { id: row.id },
      fileName: 'stored.jpg',
      activeRevision: { document_id: row.id, mime_type: 'image/jpeg', byte_size: 512 },
    }
    const queryFn = vi
      .fn()
      .mockResolvedValueOnce({ ...detail, document: { id: 'another-document' } })
      .mockResolvedValueOnce(detail)
      .mockRejectedValueOnce(new ApiError(404, { status: 404 }))
    const getOptions = queries.getContentDocumentOptions
    vi.spyOn(queries, 'getContentDocumentOptions').mockImplementation((options) => ({
      ...getOptions(options),
      queryFn,
    }))
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    function Wrapper({ children }: Readonly<{ children: ReactNode }>) {
      return createElement(QueryClientProvider, { client }, children)
    }
    const { result, unmount } = renderHook(() => useInspectorQueries(row), { wrapper: Wrapper })
    const unavailable = { fileName: null, fileType: null, fileSize: null }
    await waitFor(() => expect(result.current.inspectorDetailPending).toBe(false))
    expect(result.current.document).toMatchObject(unavailable)

    await act(() => result.current.fetchSelectedDetail(row.id))
    await waitFor(() =>
      expect(result.current.document).toMatchObject({
        fileName: 'stored.jpg',
        fileType: 'image/jpeg',
        fileSize: 512,
        status: 'failed',
      }),
    )
    expect(row.fileName).toBe('previous.txt')

    await act(() => result.current.fetchSelectedDetail(row.id))
    await waitFor(() => expect(result.current.document).toMatchObject(unavailable))
    unmount()
    client.clear()
  })
})

describe('denied query disposal', () => {
  it.each([
    queries.getLibraryCostSummaryOptions({ path: { libraryId: 'library' } }),
    queries.getWorkspaceCostSummaryOptions({ path: { workspaceId: 'workspace' } }),
  ])('discards only the denied warm summary', async ({ queryKey }) => {
    vi.useFakeTimers()
    const client = createAppQueryClient()
    const unrelated = ['allowed'] as const
    client.setQueryData(unrelated, { visible: true })
    client.setQueryData(queryKey, { costRollupFreshness: 'reconciling' })
    const request = vi.fn().mockRejectedValue({
      status: 403,
      type: 'urn:ironrag:error:forbidden',
      title: 'Forbidden',
      code: 'forbidden',
      detail: 'denied',
    })
    const observer = new QueryObserver<{ costRollupFreshness: string }>(client, {
      queryKey,
      queryFn: request,
      refetchInterval: costSummaryPollInterval,
    })
    const unsubscribe = observer.subscribe(() => {})
    await observer.refetch()
    expect(request).toHaveBeenCalledTimes(1)
    expect(observer.getCurrentResult().data).toBeUndefined()
    expect(client.getQueryData(queryKey)).toBeUndefined()
    expect(client.getQueryData(unrelated)).toEqual({ visible: true })
    await vi.advanceTimersByTimeAsync(30_000)
    expect(request).toHaveBeenCalledTimes(1)
    observer.setOptions({
      queryKey: [{ ...queryKey[0], _id: 'other-scope' }],
      queryFn: () => new Promise(() => {}),
      placeholderData: keepPreviousData,
    })
    expect(observer.getCurrentResult().data).toBeUndefined()
    unsubscribe()
    client.clear()
    vi.useRealTimers()
  })
})

describe('buildDocumentListQuery', () => {
  it('carries a cost sort across a cursor page as sortBy=cost, not a page-local reorder', () => {
    const query = buildDocumentListQuery({
      cursor: 'cursor-2',
      pageSize: 50,
      sortValue: 'cost:desc',
      derivation: { search: '', searchStatus: [], normalizedSearch: null, searchRanges: null },
      columnFilters: { cost: ['0.10'], status: ['ready'] },
      indexing: undefined,
      snapshotAt: 'T0',
    })
    expect(query).toMatchObject({
      cursor: 'cursor-2',
      limit: 50,
      sortBy: 'cost',
      sortOrder: 'desc',
      filters: '{"cost":["0.10"],"status":["ready"]}',
      snapshotAt: 'T0',
    })
  })

  it('forwards derived search and column filters inside an indexing scope', () => {
    const query = buildDocumentListQuery({
      cursor: null,
      pageSize: 25,
      sortValue: 'uploaded_at:desc',
      derivation: {
        search: '0,50',
        searchStatus: ['ready'],
        normalizedSearch: '0.50',
        searchRanges: { pipelineTime: { min: 90_000, max: 91_000 } },
      },
      columnFilters: { status: ['processing', 'queued'] },
      indexing: 'vector_gap',
      snapshotAt: null,
    })
    expect(query).toMatchObject({
      search: '0,50',
      searchStatus: 'ready',
      normalizedSearch: '0.50',
      searchRanges: '{"pipelineTime":{"min":90000,"max":91000}}',
      filters: '{"status":["processing","queued"]}',
      indexing: 'vector_gap',
    })
    expect(query.cursor).toBeUndefined()
    expect(query.status).toBeUndefined()
    expect(query.snapshotAt).toBeUndefined()
  })

  it('does not narrow lifecycle status by default inside an indexing scope', () => {
    const query = buildDocumentListQuery({
      cursor: null,
      pageSize: 50,
      sortValue: 'finished_at:asc',
      derivation: { search: '', searchStatus: [], normalizedSearch: null, searchRanges: null },
      columnFilters: undefined,
      indexing: 'graph_gap',
      snapshotAt: null,
    })
    expect(query.status).toBeUndefined()
    expect(query.filters).toBeUndefined()
    expect(query.indexing).toBe('graph_gap')
    expect(query.sortBy).toBe('finished_at')
    expect(query.sortOrder).toBe('asc')
  })
})

describe('server snapshot adoption', () => {
  it('ignores a late list response from the previous library after the new scope pins its clock', async () => {
    const oldSnapshot = '2026-10-01T12:00:00Z'
    const newSnapshot = '2026-10-01T13:00:00Z'
    let finishOld!: (page: DocumentListPageResponse) => void
    const oldPage = new Promise<DocumentListPageResponse>((resolve) => {
      finishOld = resolve
    })
    const listOptions = queries.listContentDocumentsOptions
    const optionsSpy = vi
      .spyOn(queries, 'listContentDocumentsOptions')
      .mockImplementation((options) => ({
        ...listOptions(options),
        queryFn: async () => {
          if (options.path.libraryId === 'old' && options.query?.limit === 50) return oldPage
          return {
            items: [],
            snapshotAt:
              options.query?.snapshotAt ??
              (options.path.libraryId === 'old' ? oldSnapshot : newSnapshot),
            totalCount: 0,
            costRollupFreshness: 'current',
            scopePending: false,
          }
        },
      }))
    vi.spyOn(globalThis, 'fetch').mockImplementation(async () => Response.json({ items: [] }))
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    function Wrapper({ children }: Readonly<{ children: ReactNode }>) {
      return createElement(
        QueryClientProvider,
        { client },
        createElement(
          MemoryRouter,
          { initialEntries: [`/documents?snapshotAt=${oldSnapshot}&documentId=old-selection`] },
          children,
        ),
      )
    }
    const { result, rerender, unmount } = renderHook(
      ({ libraryId }) => {
        const url = useDocumentsPageUrlState({
          libraryId,
          tableState: {
            pageSize: 50,
            sort: { key: 'uploaded_at', direction: 'desc' },
          },
          setTableState: vi.fn(),
        })
        const documents = useDocumentsQueries({
          activeLibrary: {
            id: libraryId,
            workspaceId: 'workspace',
            name: libraryId,
            createdAt: oldSnapshot,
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
        return { url, documents }
      },
      { initialProps: { libraryId: 'old' }, wrapper: Wrapper },
    )
    await waitFor(() => expect(optionsSpy).toHaveBeenCalled())
    expect(result.current.url.snapshotAt).toBe(oldSnapshot)
    rerender({ libraryId: 'new' })
    await waitFor(() => expect(result.current.url.snapshotAt).toBe(newSnapshot))
    expect(result.current.url.selectedDocumentId).toBeNull()
    const newScopeQueries = optionsSpy.mock.calls
      .map(([options]) => options)
      .filter((options) => options.path.libraryId === 'new')
    expect(newScopeQueries.length).toBeGreaterThan(0)
    expect(newScopeQueries.some((options) => options.query?.snapshotAt === oldSnapshot)).toBe(false)
    expect(newScopeQueries.some((options) => options.query?.ids === 'old-selection')).toBe(false)
    await act(async () =>
      finishOld({
        items: [],
        snapshotAt: oldSnapshot,
        totalCount: 0,
        costRollupFreshness: 'current',
        scopePending: false,
      }),
    )
    expect(result.current.url.snapshotAt).toBe(newSnapshot)
    expect(result.current.documents.snapshotAt).toBe(newSnapshot)
    unmount()
    client.clear()
  })
})
