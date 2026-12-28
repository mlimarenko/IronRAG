import { act, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router-dom'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { DEFAULT_TABLE_COLUMN_PREFERENCES, type TableColumnPreferences } from '@/components/ui'
import i18n from '@/shared/i18n'
import { formatUnpricedCalls, type CostSummary } from '@/shared/format'
import type { DocumentItem } from '@/shared/types'

import { DocumentList } from './DocumentList'
import type { useDocumentsPageUrlState } from './components/documents-page/documentsPageState'
import type { useDocumentsListController } from './components/documents-page/useDocumentsListController'
import type { useDocumentsQueries } from './components/documents-page/useDocumentsQueries'

type DocumentsQueries = ReturnType<typeof useDocumentsQueries>
type DocumentsList = ReturnType<typeof useDocumentsListController>
type UrlState = ReturnType<typeof useDocumentsPageUrlState>

type DocumentItemOverrides = { [K in keyof DocumentItem]?: DocumentItem[K] | undefined }

function buildDocument(overrides: DocumentItemOverrides = {}): DocumentItem {
  return {
    id: 'doc-1',
    documentState: 'active',
    fileName: 'handbook.txt',
    fileType: 'text/plain',
    fileSize: 1024,
    uploadedAt: '2026-08-20T09:00:00Z',
    cost: null,
    status: 'ready',
    readiness: 'graph_sparse',
    ...overrides,
  } as DocumentItem
}

function stubDocuments({
  items,
  filteredTotal,
  pagination,
}: {
  items: DocumentItem[]
  filteredTotal: number | null
  pagination?: Partial<DocumentsQueries['pagination']>
}): DocumentsQueries {
  return {
    activateListPollGrace: vi.fn(),
    clearSelectedDoc: vi.fn(),
    debouncedSearch: '',
    errorMessage: (_error: unknown, fallback: string) => fallback,
    filteredTotal,
    isLoading: false,
    isScopePending: false,
    snapshotAt: '2026-10-01T12:00:00Z',
    items,
    libraryCostSummary: null,
    loadError: null,
    loadFirstPage: vi.fn(),
    pagination: {
      canGoNext: filteredTotal !== null && filteredTotal > items.length,
      canGoPrevious: false,
      currentPageNumber: 1,
      goToNextPage: vi.fn(),
      goToPage: vi.fn(),
      goToPreviousPage: vi.fn(),
      pageSize: 50,
      pageTargets: [],
      paginationError: null,
      retryPagination: vi.fn(),
      navigating: false,
      show: false,
      totalPages: null,
      visibleRangeStart: items.length ? 1 : 0,
      visibleRangeEnd: items.length,
      ...pagination,
    },
    searchDerivation: { search: '', searchStatus: [], normalizedSearch: null, searchRanges: null },
    selectDoc: vi.fn(),
    selectedDoc: null,
    serverFacets: {
      page: () => undefined,
      onOpen: vi.fn(),
      onSearch: vi.fn(),
      onLoadMore: vi.fn(),
    },
    sortBy: 'uploaded_at',
    sortOrder: 'desc',
    webRuns: [],
    webRunsFailed: false,
    webRunsRefreshing: false,
    workspaceCostSummary: null,
  } as unknown as DocumentsQueries
}

function stubList(overrides: Record<string, unknown> = {}) {
  return {
    batches: [],
    clearSelection: vi.fn(),
    expandingSelection: false,
    handleBulkCancel: vi.fn(),
    handleBulkDelete: vi.fn(),
    handleBulkReprocess: vi.fn(),
    isSelectionPending: () => false,
    pendingIds: new Set<string>(),
    reprocessDocument: vi.fn(),
    selectAllMatching: vi.fn(),
    selectedIds: new Set<string>(),
    dismissBatch: vi.fn(),
    setSelectedIds: vi.fn(),
    showSelectAllMatching: false,
    toggleAllVisible: vi.fn(),
    toggleSelection: vi.fn(),
    ...overrides,
  } as unknown as DocumentsList
}

function stubUrl(overrides: Partial<UrlState> = {}): UrlState {
  const searchQuery = overrides.searchQuery ?? ''
  return {
    applyGridState: vi.fn(),
    columnFilters: undefined,
    filters: {},
    filtersKey: '',
    gridState: {
      search: searchQuery,
      sort: { columnId: 'uploaded_at', direction: 'desc' },
      filters: {},
      page: 1,
      pageSize: 50,
    },
    indexing: undefined,
    indexingBucket: null,
    pageSize: 50,
    searchQuery,
    selectedDocumentId: null,
    snapshotAt: null,
    sortValue: 'uploaded_at:desc',
    tab: 'documents',
    updateSearchParamState: vi.fn(),
    ...overrides,
  }
}

function listElement({
  canWrite = false,
  columnPreferences = DEFAULT_TABLE_COLUMN_PREFERENCES,
  documents,
  list,
  onColumnPreferencesChange = vi.fn(),
  onOpenDocument,
  url,
}: {
  canWrite?: boolean
  columnPreferences?: TableColumnPreferences
  documents: DocumentsQueries
  list: DocumentsList
  onColumnPreferencesChange?: (next: TableColumnPreferences) => void
  onOpenDocument?: (document: DocumentItem) => void
  url: UrlState
}) {
  return (
    <MemoryRouter>
      <DocumentList
        canWrite={canWrite}
        columnPreferences={columnPreferences}
        documents={documents}
        fallbackFocus={() => null}
        list={list}
        locale="en"
        onColumnPreferencesChange={onColumnPreferencesChange}
        onOpenDocument={onOpenDocument ?? documents.selectDoc}
        url={url}
      />
    </MemoryRouter>
  )
}

function renderList(props: Parameters<typeof listElement>[0]) {
  return render(listElement(props))
}

describe('DocumentList selection actions', () => {
  it('requires a new confirmation when a different selection has the same size', async () => {
    await i18n.changeLanguage('en')
    const user = userEvent.setup()
    const documents = stubDocuments({
      items: [buildDocument(), buildDocument({ id: 'doc-2', fileName: 'second.txt' })],
      filteredTotal: 2,
    })
    const first = stubList({ selectedIds: new Set(['doc-1']) })
    const second = stubList({ selectedIds: new Set(['doc-2']) })
    const props = { canWrite: true, documents, url: stubUrl() }
    const view = renderList({ ...props, list: first })
    const open = () => user.click(screen.getByRole('button', { name: 'Delete selected' }))
    await open()
    expect(screen.getByRole('dialog')).toHaveAccessibleDescription(/Documents to delete: 1/)
    view.rerender(listElement({ ...props, list: second }))
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(first.handleBulkDelete).not.toHaveBeenCalled()
    expect(second.handleBulkDelete).not.toHaveBeenCalled()
    await open()
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete' }))
    expect(second.handleBulkDelete).toHaveBeenCalledOnce()
  })

  it('opens the document from a data cell but does not open it from the checkbox', async () => {
    await i18n.changeLanguage('en')
    const user = userEvent.setup()
    const document = buildDocument()
    const documents = stubDocuments({
      items: [document],
      filteredTotal: 1,
    })
    const list = stubList()
    renderList({ documents, list, url: stubUrl() })
    const row = screen.getByRole('row', { name: /handbook\.txt/ })

    await user.click(within(row).getByRole('cell', { name: 'text/plain' }))
    expect(documents.selectDoc).toHaveBeenCalledExactlyOnceWith(document)
    expect(list.toggleAllVisible).not.toHaveBeenCalled()

    await user.click(within(row).getByRole('checkbox'))
    expect(list.toggleAllVisible).toHaveBeenCalledExactlyOnceWith(true, [document])
    expect(documents.selectDoc).toHaveBeenCalledTimes(1)
  })

  for (const [locale, label] of [
    ['en', 'Clear selection'],
    ['ru', 'Снять выделение'],
  ] as const) {
    it.each([false, true])(
      `names every bulk action and clears selection in ${locale} with canWrite=%s`,
      async (canWrite) => {
        await i18n.changeLanguage(locale)
        const list = stubList({ selectedIds: new Set(['doc-1']) })
        renderList({
          canWrite,
          documents: stubDocuments({
            items: [buildDocument()],
            filteredTotal: 1,
          }),
          list,
          url: stubUrl(),
        })

        const clear = screen.getByRole('button', { name: label })
        const actions = within(clear.parentElement!).getAllByRole('button')
        expect(actions).toHaveLength(canWrite ? 4 : 1)
        for (const action of actions) expect(action).toHaveAccessibleName()
        act(() => clear.focus())
        await userEvent.setup().keyboard('{Enter}')
        expect(list.clearSelection).toHaveBeenCalledTimes(1)
        expect(list.handleBulkCancel).not.toHaveBeenCalled()
        expect(list.handleBulkDelete).not.toHaveBeenCalled()
        expect(list.handleBulkReprocess).not.toHaveBeenCalled()
      },
    )
  }
})

describe('DocumentList empty state', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  it('keeps unnamed operational rows visible with absent size distinct from zero', () => {
    renderList({
      documents: stubDocuments({
        items: [
          buildDocument({
            fileName: null,
            fileType: null,
            fileSize: null,
            externalKey: 'operational-identity',
          }),
          buildDocument({ id: 'zero-byte', fileName: 'empty.txt', fileSize: 0 }),
        ],
        filteredTotal: 2,
      }),
      list: stubList(),
      url: stubUrl(),
    })
    const absent = within(screen.getByRole('table')).getByText('Not available').closest('tr')!
    expect(absent).not.toHaveTextContent('0 B')
    expect(screen.getByText('empty.txt').closest('tr')).toHaveTextContent('0 B')
  })

  it('names a filtered empty set instead of claiming the library is empty', () => {
    renderList({
      documents: stubDocuments({ items: [], filteredTotal: null }),
      list: stubList(),
      url: stubUrl({ columnFilters: { status: ['failed'] } }),
    })

    // "No documents yet" is the true-empty-library sentence; a status filter
    // that matched nothing is a different statement.
    expect(screen.queryByText('No documents yet')).not.toBeInTheDocument()
    expect(screen.getByText('No documents in this filter')).toBeInTheDocument()
  })

  it.each([null, 0])(
    'offers only a reset for an empty index result with total %s',
    (filteredTotal) => {
      renderList({
        canWrite: true,
        documents: stubDocuments({ items: [], filteredTotal }),
        list: stubList(),
        url: stubUrl({ indexing: 'vector_gap', indexingBucket: 'vectorgap' }),
      })

      expect(screen.queryByText('No documents yet')).not.toBeInTheDocument()
      expect(screen.getByRole('status')).toHaveTextContent(
        'No documents are missing their semantic index',
      )
      expect(screen.queryByRole('table')).toBeNull()
      expect(screen.queryByRole('note')).toBeNull()
      expect(screen.getByRole('button')).toHaveAccessibleName('Clear indexing filter')
    },
  )

  it('keeps search and filters editable when a search narrows an index result to zero', () => {
    renderList({
      canWrite: true,
      documents: stubDocuments({ items: [], filteredTotal: 0 }),
      list: stubList(),
      url: stubUrl({ indexing: 'vector_gap', indexingBucket: 'vectorgap', searchQuery: 'missing' }),
    })

    expect(screen.getByDisplayValue('missing')).toBeEnabled()
    expect(screen.getByRole('button', { name: 'Values in Status' })).toBeEnabled()
    expect(screen.getByRole('note')).toHaveTextContent('Documents missing their semantic index')
    expect(screen.queryByText('No documents are missing their semantic index')).toBeNull()
    expect(screen.queryByText(/No document on this page can be reprocessed/)).toBeNull()
  })

  it.each([
    { isScopePending: true },
    { isLoading: true },
    { loadError: 'Could not load documents' },
  ])('does not treat an unsettled index result as empty: %o', (state) => {
    renderList({
      documents: {
        ...stubDocuments({ items: [], filteredTotal: 0 }),
        ...state,
      },
      list: stubList(),
      url: stubUrl({ indexing: 'graph_gap', indexingBucket: 'graphgap' }),
    })

    expect(screen.queryByText('No ready documents are missing fact relationships')).toBeNull()
    expect(screen.getByRole('button', { name: 'Clear indexing filter' })).toBeEnabled()
  })

  it('keeps the true-empty library message for an unfiltered list', () => {
    renderList({
      documents: stubDocuments({ items: [], filteredTotal: 0 }),
      list: stubList(),
      url: stubUrl(),
    })

    expect(screen.getByText('No documents yet')).toBeInTheDocument()
  })
})

describe('DocumentList pagination summary', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  it('hides the old scope count and select-all action under a pending new search', () => {
    renderList({
      documents: {
        ...stubDocuments({
          items: [buildDocument()],
          filteredTotal: 21,
        }),
        isScopePending: true,
      },
      list: stubList({ selectedIds: new Set(['doc-1']), showSelectAllMatching: true }),
      url: stubUrl({ searchQuery: 'new search' }),
    })
    expect(screen.queryByText('21 rows')).not.toBeInTheDocument()
    expect(screen.queryByText('Row 1 of 21')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Select all 21' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Values in Status' })).toBeInTheDocument()
    expect(screen.getByRole('table').closest('.data-grid')).toHaveAttribute('aria-busy', 'true')
  })

  it('omits the total when the filtered total is unknown', () => {
    // The vector/graph gap buckets carry no count in the status aggregate.
    // Printing the visible range end as a total states a number that is not
    // this set's size.
    const items = [buildDocument({ id: 'a' }), buildDocument({ id: 'b' })]
    renderList({
      documents: stubDocuments({
        items,
        filteredTotal: null,
      }),
      list: stubList(),
      url: stubUrl({ indexing: 'graph_gap', indexingBucket: 'graphgap' }),
    })

    expect(screen.getByText('1–2')).toBeInTheDocument()
    expect(screen.queryByText('1–2 of 2')).not.toBeInTheDocument()
  })

  it('keeps the total when the filtered total is known', () => {
    const items = [buildDocument({ id: 'a' }), buildDocument({ id: 'b' })]
    renderList({
      documents: stubDocuments({
        items,
        filteredTotal: 42,
      }),
      list: stubList(),
      url: stubUrl(),
    })

    expect(screen.getByText('1–2 of 42')).toBeInTheDocument()
  })

  it('does not mark the grid busy while a background page transition runs', () => {
    renderList({
      documents: stubDocuments({
        items: [buildDocument()],
        filteredTotal: 42,
        pagination: {
          navigating: true,
          canGoNext: false,
          pageTargets: [1, 2],
          totalPages: 2,
        },
      }),
      list: stubList(),
      url: stubUrl(),
    })

    const grid = screen.getByRole('table').closest('.data-grid')
    expect(grid).not.toHaveAttribute('aria-busy')
    expect(screen.getByRole('button', { name: 'Page 2' })).toBeEnabled()
    for (const name of ['Previous', 'Next']) {
      expect(screen.getByRole('button', { name })).toHaveAttribute('aria-disabled', 'true')
    }
  })

  it('shows a localized page failure with a retry that keeps the current page', async () => {
    const retryPagination = vi.fn()
    renderList({
      documents: stubDocuments({
        items: [buildDocument()],
        filteredTotal: 42,
        pagination: {
          paginationError: 'Could not open the requested page',
          retryPagination,
        },
      }),
      list: stubList(),
      url: stubUrl(),
    })

    const alert = screen.getByRole('alert')
    expect(alert).toHaveTextContent('Could not open the requested page')
    await userEvent.setup().click(within(alert).getByRole('button', { name: 'Try again' }))
    expect(retryPagination).toHaveBeenCalledOnce()
  })
})

describe('DocumentList column headers', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  it('offers cost sorting in the column on first render and sends it to the server', async () => {
    // Regression: Cost used to be a page-local sort that never reached the
    // list request. The header must now drive the shared grid state, whose sort
    // is what crosses the wire.
    const applyGridState = vi.fn()
    const url = stubUrl({ applyGridState })
    renderList({
      documents: stubDocuments({
        items: [buildDocument({ id: 'a' })],
        filteredTotal: 10,
      }),
      list: stubList(),
      url,
    })

    await userEvent
      .setup()
      .click(within(screen.getByRole('columnheader', { name: /Cost/ })).getAllByRole('button')[0]!)

    expect(applyGridState).toHaveBeenCalledOnce()
    expect(applyGridState.mock.calls[0]![0](url.gridState)).toEqual(
      expect.objectContaining({ sort: { columnId: 'cost', direction: 'asc' } }),
    )
  })
})

describe('DocumentList column settings', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  it('opens localized column settings and forwards the chosen layout', async () => {
    const onColumnPreferencesChange = vi.fn()
    renderList({
      documents: stubDocuments({
        items: [buildDocument()],
        filteredTotal: 1,
      }),
      list: stubList(),
      onColumnPreferencesChange,
      url: stubUrl(),
    })
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: 'Columns' }))
    const dialog = screen.getByRole('dialog', { name: 'Columns' })
    const status = within(dialog).getByRole('checkbox', { name: 'Show Status column' })
    expect(status).toBeChecked()
    await user.click(status)
    expect(onColumnPreferencesChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ hidden: ['status'] }),
    )
    expect(within(dialog).getByRole('spinbutton', { name: 'Width of Name column' })).toHaveValue(
      204,
    )
    expect(within(dialog).getByRole('button', { name: 'Pin Name column' })).toBeInTheDocument()
  })
})

describe('DocumentList cost freshness', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en')
  })

  const cases: {
    name: string
    summary: CostSummary | null
    exactTitle?: string
    display?: string
  }[] = [
    { name: 'absent summary', summary: null },
    {
      name: 'unpriced calls without a known charge',
      summary: {
        costRollupFreshness: 'current',
        costCoverage: 'unknown',
        unpricedProviderCallCount: 1,
      },
      display: 'Unknown',
    },
    { name: 'missing currency', summary: { costRollupFreshness: 'current', totalCost: '1.23' } },
    {
      name: 'known zero',
      summary: {
        costRollupFreshness: 'current',
        totalCost: '0',
        currencyCode: 'USD',
        costCoverage: 'complete',
      },
      exactTitle: '0 USD',
      display: 'USD 0.00',
    },
    {
      name: 'partial exact decimal',
      summary: {
        costRollupFreshness: 'current',
        totalCost: '9007199254740993.000000000000000001',
        currencyCode: 'USD',
        costCoverage: 'partial',
        unpricedProviderCallCount: 2,
      },
      exactTitle: '9007199254740993.000000000000000001 USD',
      display: '≥ USD 9,007,199,254,740,993.00',
    },
    {
      name: 'stale amount in a reconciling summary',
      summary: {
        costRollupFreshness: 'reconciling',
        totalCost: '123.45',
        currencyCode: 'USD',
        unpricedProviderCallCount: 2,
      },
      display: 'Updating…',
    },
  ]

  it.each(cases)(
    'shows exact cost details only for a known amount: $name',
    async ({ summary, exactTitle, display }) => {
      const { container } = renderList({
        documents: {
          ...stubDocuments({
            items: [buildDocument()],
            filteredTotal: 1,
          }),
          libraryCostSummary: summary,
        },
        list: stubList(),
        url: stubUrl(),
      })
      const unpricedSuffix =
        exactTitle && summary?.unpricedProviderCallCount
          ? ` · ${formatUnpricedCalls(summary.unpricedProviderCallCount, i18n.getFixedT('en'), 'en')}`
          : ''
      const cell = within(container).getByText('Library cost').parentElement!
      expect(within(cell).getByText(display ?? i18n.t('common.notAvailable'))).toBeInTheDocument()
      expect(cell).not.toHaveAttribute('title')
      if (exactTitle) {
        await userEvent.click(cell)
        expect(screen.getByRole('dialog', { name: 'Library cost' })).toHaveTextContent(
          `Library cost: ${exactTitle}${unpricedSuffix}`,
        )
      }
      if (summary?.costRollupFreshness === 'reconciling') {
        expect(cell.textContent).not.toContain('123.45')
        expect(cell).not.toHaveRole('button')
      }
    },
  )

  it('marks a reconciling cost cell as updating, never a fabricated amount', () => {
    const { container } = renderList({
      documents: {
        ...stubDocuments({
          items: [buildDocument()],
          filteredTotal: 1,
        }),
        libraryCostSummary: {
          costRollupFreshness: 'reconciling',
          totalCost: null,
          currencyCode: null,
          providerCallCount: null,
          unpricedProviderCallCount: null,
          costCoverage: null,
        },
      } as unknown as DocumentsQueries,
      list: stubList(),
      url: stubUrl(),
    })

    expect(within(container).getByText('Library cost').parentElement).toHaveTextContent('Updating')
    expect(container.textContent).not.toContain('\u2265')
  })
})
