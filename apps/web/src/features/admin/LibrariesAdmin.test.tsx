import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryRouter, RouterProvider } from 'react-router-dom'
import { toast } from 'sonner'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'
import type { CatalogLibraryResponse } from '@/shared/api/generated'
import type { AdminLibrariesFilters } from './libraries/api/useLibrariesAdmin'
import type { AdminLibrariesPage, AdminLibraryRow } from './libraries/model/librariesAdapter'
import LibrariesAdmin from './LibrariesAdmin'

const workspace = { displayName: 'Workspace One', id: 'workspace-1', slug: 'workspace-one' }

const adminWorkspaces = [workspace]

const readyRow: AdminLibraryRow = {
  costSummary: {
    costCoverage: 'complete',
    currencyCode: 'USD',
    documentCount: 12,
    providerCallCount: 40,
    totalCost: '1.5',
    unpricedProviderCallCount: 0,
  },
  displayName: 'Library One',
  documentCount: 9,
  queuedJobCount: 7,
  id: 'library-1',
  includeDocumentHintInMcpAnswers: true,
  lifecycleState: 'active',
  readiness: { missingBindingPurposes: [], ready: true },
  slug: 'library-one',
  workspace,
}

const unknownCostRow: AdminLibraryRow = {
  costSummary: null,
  displayName: 'Library Two',
  documentCount: 0,
  queuedJobCount: 0,
  id: 'library-2',
  includeDocumentHintInMcpAnswers: true,
  lifecycleState: 'active',
  readiness: { missingBindingPurposes: [], ready: true },
  slug: 'library-two',
  workspace,
}

const blockedRow: AdminLibraryRow = {
  costSummary: null,
  displayName: 'Library Three',
  documentCount: 3,
  queuedJobCount: 0,
  id: 'library-3',
  includeDocumentHintInMcpAnswers: true,
  lifecycleState: 'archived',
  readiness: {
    missingBindingPurposes: ['extract_text', 'extract_graph', 'embed_chunk'],
    ready: false,
  },
  slug: 'library-three',
  workspace,
}

const catalogLibrary: CatalogLibraryResponse = {
  description: null,
  displayName: readyRow.displayName,
  extractionPrompt: null,
  id: readyRow.id,
  includeDocumentHintInMcpAnswers: true,
  ingestionReadiness: { missingBindingPurposes: [], ready: true },
  lifecycleState: 'active',
  recognitionPolicy: { rasterImageEngine: 'vision' },
  retrievalConfig: { lexical: { textSearchConfig: 'english' } },
  runtimeReadiness: { missingBindingPurposes: [] },
  slug: readyRow.slug,
  webIngestPolicy: {
    crawlFilter: { allowPatterns: [], blockPatterns: [] },
    materializationFilter: { allowPatterns: [], blockPatterns: [] },
  },
  workspaceId: workspace.id,
}

const createdLibrary: CatalogLibraryResponse = {
  ...catalogLibrary,
  displayName: 'Handbook',
  id: 'library-new',
  slug: 'handbook',
}

const page = (items: AdminLibraryRow[], totalCount = items.length): AdminLibrariesPage => ({
  aggregateCostSummary: readyRow.costSummary,
  facets: { activeCount: items.length, readyCount: 1, workspaceCount: 1 },
  items,
  totalCount,
})

const mocks = vi.hoisted(() => {
  const state: {
    latestFilters: AdminLibrariesFilters | null
    listState: 'loading' | 'error' | 'ready'
    page: AdminLibrariesPage | null
  } = {
    latestFilters: null,
    listState: 'ready',
    page: null,
  }
  return {
    ...state,
    beginSelectionWrite: vi.fn(),
    createLibrary: vi.fn(),
    deleteLibrary: vi.fn(),
    deletingId: null as string | null,
    downloadLibrarySnapshot: vi.fn(),
    downloadWorkspaceSnapshot: vi.fn(),
    loadLibrary: vi.fn(),
    refetch: vi.fn(),
    refreshSession: vi.fn(),
    restoreSnapshot: vi.fn(),
    saveSettings: vi.fn(),
    setActiveLibrary: vi.fn(),
  }
})

vi.mock('sonner', () => ({
  toast: {
    error: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
  },
}))

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => ({
    activeWorkspace: { createdAt: '', id: workspace.id, name: workspace.displayName },
    beginSelectionWrite: mocks.beginSelectionWrite,
    locale: 'en',
    refreshSession: mocks.refreshSession,
    setActiveLibrary: mocks.setActiveLibrary,
  }),
}))

vi.mock('@/features/admin/libraries/api/useIngestActivity', () => ({
  useIngestActivity: () => ({
    data: undefined,
    isError: false,
    isLoading: false,
    refetch: vi.fn(),
  }),
}))

vi.mock('@/features/admin/libraries/api/useLibrariesAdmin', () => ({
  downloadLibrarySnapshot: (...args: unknown[]) => mocks.downloadLibrarySnapshot(...args),
  downloadWorkspaceSnapshot: (...args: unknown[]) => mocks.downloadWorkspaceSnapshot(...args),
  useDebouncedValue: <T,>(value: T) => value,
  useLibraryFacets: () => ({
    serverFacets: {
      page: () => undefined,
      onOpen: vi.fn(),
      onSearch: vi.fn(),
      onLoadMore: vi.fn(),
    },
  }),
  useAdminLibrariesQuery: (filters: AdminLibrariesFilters) => {
    mocks.latestFilters = filters
    if (mocks.listState === 'loading') {
      return {
        data: undefined,
        isError: false,
        isFetching: false,
        isLoading: true,
        refetch: mocks.refetch,
      }
    }
    if (mocks.listState === 'error') {
      return {
        data: undefined,
        isError: true,
        isFetching: false,
        isLoading: false,
        refetch: mocks.refetch,
      }
    }
    const data = mocks.page
    if (!data) {
      return {
        data: undefined,
        isError: false,
        isFetching: false,
        isLoading: false,
        refetch: mocks.refetch,
      }
    }
    if (filters.search === 'nomatch') {
      return {
        data: { ...data, items: [], totalCount: 0 },
        isError: false,
        isFetching: false,
        isLoading: false,
        refetch: mocks.refetch,
      }
    }
    if (filters.offset >= 50) {
      return {
        data: { ...data, items: [unknownCostRow], totalCount: data.totalCount },
        isError: false,
        isFetching: false,
        isLoading: false,
        refetch: mocks.refetch,
      }
    }
    return { data, isError: false, isFetching: false, isLoading: false, refetch: mocks.refetch }
  },
  useLibraryAdminMutations: () => ({
    createLibrary: { isPending: false, mutateAsync: mocks.createLibrary },
    deleteLibrary: {
      isPending: mocks.deletingId !== null,
      variables: { libraryId: mocks.deletingId },
      mutateAsync: mocks.deleteLibrary,
    },
    loadLibrary: mocks.loadLibrary,
    restoreSnapshot: { isPending: false, mutateAsync: mocks.restoreSnapshot },
    saveSettings: { isPending: false, mutateAsync: mocks.saveSettings },
  }),
  useLibraryWorkspaces: () => ({
    data: adminWorkspaces,
    isError: false,
    isLoading: false,
  }),
  useLibraryInspectorQueries: () => ({
    completedJobs: { data: { items: [] }, isError: false, isLoading: false },
    failedJobs: { data: { items: [] }, isError: false, isLoading: false },
    library: { data: catalogLibrary, isError: false, isFetchedAfterMount: true },
    queue: { data: { summary: { total: 0 } }, isError: false, isLoading: false },
    retrieval: {
      data: { lexical: { textSearchConfig: 'english' } },
      isError: false,
      isFetchedAfterMount: true,
    },
    state: {
      data: { state: { degradedState: 'healthy', failedDocumentCount: 0 } },
      isError: false,
      isLoading: false,
    },
  }),
}))

function renderLibraries(initialEntry = '/admin/libraries') {
  const router = createMemoryRouter(
    [
      { element: <LibrariesAdmin />, path: '/admin/libraries' },
      { element: <div>Documents page</div>, path: '/documents' },
      { element: <div>AI admin</div>, path: '/admin/ai' },
      { element: <div>Library queue</div>, path: '/admin/queue' },
    ],
    { initialEntries: [initialEntry] },
  )
  return { router, ...render(<RouterProvider router={router} />) }
}

function libraryRow(name: RegExp): HTMLTableRowElement {
  const table = screen.getByRole('table')
  const row = within(table).getByRole('button', { name }).closest('tr')
  if (!row) throw new Error('library row did not render')
  return row
}

describe('LibrariesAdmin', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    mocks.listState = 'ready'
    mocks.page = page([readyRow, unknownCostRow, blockedRow], 3)
    mocks.loadLibrary.mockResolvedValue(catalogLibrary)
    mocks.createLibrary.mockResolvedValue(createdLibrary)
    mocks.setActiveLibrary.mockResolvedValue(true)
    mocks.beginSelectionWrite.mockReturnValue({
      identityIsCurrent: () => true,
      selectionIsCurrent: () => true,
    })
    mocks.saveSettings.mockResolvedValue(undefined)
    mocks.deleteLibrary.mockResolvedValue(undefined)
    mocks.deletingId = null
    mocks.restoreSnapshot.mockResolvedValue(undefined)
    mocks.refreshSession.mockResolvedValue(undefined)
    await i18n.changeLanguage('en')
  })

  it('restores server query state from a shared URL and browser history', async () => {
    const filters = JSON.stringify({ library: ['string:Library One'], cost: ['null'] })
    const params = new URLSearchParams({
      q: 'handbook',
      sort: 'documents:desc',
      filters,
      page: '2',
      pageSize: '25',
    })
    const { router } = renderLibraries(`/admin/libraries?${params}`)
    expect(mocks.latestFilters).toMatchObject({
      search: 'handbook',
      sortBy: 'documents',
      sortOrder: 'desc',
      filters: { library: ['Library One'], cost: [null] },
      offset: 25,
      limit: 25,
    })
    await act(async () => {
      await router.navigate('/admin/libraries?q=other')
    })
    expect(mocks.latestFilters?.search).toBe('other')
    await act(async () => {
      await router.navigate(-1)
    })
    expect(mocks.latestFilters).toMatchObject({
      search: 'handbook',
      filters: { library: ['Library One'], cost: [null] },
      offset: 25,
    })
  })

  it('does not turn a malformed URL key into a null, zero or false filter', () => {
    const filters = JSON.stringify({
      calls: ['string:abc', 'number:0', 'null', 'number:-1'],
      workspace: ['boolean:false', 'string:null'],
      readiness: ['string:true', 'boolean:false'],
      documents: ['number:0.5', 'number:9007199254740992'],
      queue: ['string:0'],
      cost: ['string:invalid', 'null'],
    })
    renderLibraries(`/admin/libraries?${new URLSearchParams({ filters })}`)
    expect(mocks.latestFilters?.filters).toEqual({
      calls: [0, null],
      workspace: ['null'],
      readiness: [false],
      cost: [null],
    })
  })

  it('links a nonzero queued count to the exact library without changing the shell selection', async () => {
    const { router } = renderLibraries()
    const link = within(screen.getByRole('table')).getByRole('link', {
      name: 'Open queue for Library One — jobs: 7',
    })
    expect(link).toHaveTextContent('7')
    await userEvent.setup().click(link)
    expect(router.state.location.pathname).toBe('/admin/queue')
    expect(new URLSearchParams(router.state.location.search).get('libraryId')).toBe(readyRow.id)
    expect(new URLSearchParams(router.state.location.search).get('status')).toBe('queued')
    expect(mocks.setActiveLibrary).not.toHaveBeenCalled()
  })

  it('renders a zero queued count as non-interactive text', () => {
    renderLibraries()
    const row = libraryRow(/Library Two/)
    expect(within(row).queryByRole('link', { name: /Open queue/ })).not.toBeInTheDocument()
    const queueColumn = within(screen.getByRole('table'))
      .getAllByRole('columnheader')
      .findIndex((header) => /In queue/i.test(header.textContent ?? ''))
    expect(queueColumn).toBeGreaterThanOrEqual(0)
    const queueCell = within(row).getAllByRole('cell')[queueColumn]
    expect(queueCell).toHaveTextContent('0')
    expect(queueCell?.querySelector('a, button, [tabindex]')).toBeNull()
  })

  it('does not open documents when the library read returns to a different shell', async () => {
    let active = true
    let resolveLibrary!: (library: CatalogLibraryResponse) => void
    mocks.loadLibrary.mockReturnValueOnce(
      new Promise<CatalogLibraryResponse>((resolve) => {
        resolveLibrary = resolve
      }),
    )
    mocks.beginSelectionWrite.mockReturnValue({
      identityIsCurrent: () => active,
      selectionIsCurrent: () => active,
    })
    const { router } = renderLibraries()
    const row = libraryRow(/Library One/)
    await userEvent.setup().click(within(row).getByRole('button', { name: 'Go to Documents' }))
    expect(mocks.loadLibrary).toHaveBeenCalledWith(readyRow.id)

    active = false
    await act(async () => resolveLibrary(catalogLibrary))

    expect(router.state.location.pathname).toBe('/admin/libraries')
    expect(mocks.setActiveLibrary).not.toHaveBeenCalled()
    expect(toast.error).not.toHaveBeenCalled()
  })

  it('shows the loading state', () => {
    mocks.listState = 'loading'
    mocks.page = null
    renderLibraries()

    expect(screen.getByRole('table').closest('.data-grid')).toHaveAttribute('aria-busy', 'true')
  })

  it('shows a load error', () => {
    mocks.listState = 'error'
    mocks.page = null
    renderLibraries()

    expect(screen.getByText('Failed to load libraries')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument()
  })

  it('shows the empty directory', () => {
    mocks.page = page([], 0)
    renderLibraries()

    expect(screen.getByText('No libraries yet')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Create library' })).toBeVisible()
    expect(screen.queryByRole('searchbox')).toBeNull()
    expect(screen.queryByText('Workspaces')).toBeNull()
  })

  it('creates a library in the selected workspace and selects it exactly', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.click(screen.getByRole('button', { name: 'Create library' }))
    const dialog = await screen.findByRole('dialog', { name: 'Create library' })
    await user.type(within(dialog).getByRole('textbox', { name: /Library name/ }), '  Handbook  ')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))

    await waitFor(() => {
      expect(mocks.createLibrary).toHaveBeenCalledWith({
        name: 'Handbook',
        workspaceId: workspace.id,
      })
    })
    expect(mocks.createLibrary).toHaveBeenCalledTimes(1)
    expect(mocks.setActiveLibrary).toHaveBeenCalledWith(
      expect.objectContaining({
        id: createdLibrary.id,
        name: 'Handbook',
        workspaceId: workspace.id,
      }),
      expect.any(Function),
    )
    expect(mocks.refreshSession).not.toHaveBeenCalled()
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Create library' })).not.toBeInTheDocument()
    })
  })

  it('does not land a create that answers after the reader signed out', async () => {
    const user = userEvent.setup()
    let resolveCreate!: (library: CatalogLibraryResponse) => void
    mocks.createLibrary.mockReturnValue(
      new Promise<CatalogLibraryResponse>((resolve) => {
        resolveCreate = resolve
      }),
    )
    // The captured shell belongs to the person who has since signed out.
    mocks.beginSelectionWrite.mockReturnValue({
      identityIsCurrent: () => false,
      selectionIsCurrent: () => true,
    })
    renderLibraries()
    await user.click(screen.getByRole('button', { name: 'Create library' }))
    const dialog = await screen.findByRole('dialog', { name: 'Create library' })
    await user.type(within(dialog).getByRole('textbox', { name: /Library name/ }), 'Handbook')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))
    await waitFor(() => expect(mocks.createLibrary).toHaveBeenCalledTimes(1))

    resolveCreate(createdLibrary)
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Create library' })).not.toBeInTheDocument()
    })
    expect(mocks.setActiveLibrary).not.toHaveBeenCalled()
    expect(toast.success).not.toHaveBeenCalled()
  })

  it('confirms a create whose library this shell cannot select', async () => {
    const user = userEvent.setup()
    mocks.setActiveLibrary.mockResolvedValue(false)
    renderLibraries()
    await user.click(screen.getByRole('button', { name: 'Create library' }))
    const dialog = await screen.findByRole('dialog', { name: 'Create library' })
    await user.type(within(dialog).getByRole('textbox', { name: /Library name/ }), 'Handbook')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))

    await waitFor(() => {
      expect(mocks.setActiveLibrary).toHaveBeenCalledWith(
        expect.objectContaining({ id: createdLibrary.id, name: 'Handbook' }),
        expect.any(Function),
      )
      expect(toast.success).toHaveBeenCalledWith(
        'Library created, but it could not be opened in this view.',
      )
      expect(screen.queryByRole('dialog', { name: 'Create library' })).not.toBeInTheDocument()
    })
  })

  it('keeps the draft and reports a failed create in the dialog', async () => {
    const user = userEvent.setup()
    mocks.createLibrary.mockRejectedValueOnce(new Error('workspace is not writable'))
    renderLibraries()
    await user.click(screen.getByRole('button', { name: 'Create library' }))
    const dialog = await screen.findByRole('dialog', { name: 'Create library' })
    const name = within(dialog).getByRole('textbox', { name: /Library name/ })
    await user.type(name, 'Handbook')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))

    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Could not confirm creation. Check the library list before trying again.',
    )
    expect(name).toHaveValue('Handbook')
    expect(mocks.setActiveLibrary).not.toHaveBeenCalled()
    expect(toast.error).not.toHaveBeenCalled()
  })

  it('shows an empty filtered state after search', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.type(screen.getByRole('searchbox', { name: 'Library or workspace' }), 'nomatch')

    await waitFor(() => {
      expect(screen.getByText('No matching libraries')).toBeInTheDocument()
    })
    expect(screen.getByRole('searchbox')).toHaveFocus()
    expect(screen.queryByRole('button', { name: 'Next' })).toBeNull()
    await user.clear(screen.getByRole('searchbox'))
    expect(libraryRow(/Library One/)).toBeVisible()
  })

  it('renders metrics and the library table', () => {
    renderLibraries()

    expect(screen.getByText('Workspaces')).toBeInTheDocument()
    expect(screen.getByText('1 ready · 2 blocked')).toBeInTheDocument()
    expect(screen.getAllByText('USD 1.50').length).toBeGreaterThan(0)
    expect(screen.getByText('40 provider calls')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: /Library One/ }).length).toBeGreaterThan(0)
  })

  it('prints a partial total as an amount with the unpriced note beneath it', () => {
    mocks.page = {
      ...page([readyRow, unknownCostRow, blockedRow], 3),
      aggregateCostSummary: {
        costCoverage: 'partial',
        currencyCode: 'USD',
        documentCount: 12,
        providerCallCount: 875_740,
        totalCost: '720.45',
        unpricedProviderCallCount: 12_567,
      },
    }
    renderLibraries()

    const card = screen.getByText('Total cost').closest('.metric-card')
    if (!(card instanceof HTMLElement)) throw new Error('Total cost card did not render')
    expect(card.querySelector('strong')).toHaveTextContent('≥ USD 720.45')
    expect(within(card).getByText('12,567 unpriced calls')).toBeInTheDocument()
    expect(within(card).getByText('875,740 provider calls')).toBeInTheDocument()
    expect(card.querySelector('strong')).not.toHaveTextContent('unpriced')
  })

  it('renders unknown cost placeholders', () => {
    renderLibraries()

    expect(screen.getAllByText('Cost unknown').length).toBeGreaterThan(0)
    expect(screen.getAllByText('Not available').length).toBeGreaterThan(0)
  })

  it('summarizes extra blocked binding purposes with +1', () => {
    renderLibraries()

    expect(screen.getByText(/Document Understanding, Graph Extraction \+1/)).toBeInTheDocument()
  })

  it('debounces search into the libraries query', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.type(screen.getByRole('searchbox', { name: 'Library or workspace' }), 'alpha')

    await waitFor(() => {
      expect(mocks.latestFilters).toMatchObject({ search: 'alpha' })
    })
  })

  it('pages to the next offset', async () => {
    const user = userEvent.setup()
    mocks.page = page([readyRow], 51)
    renderLibraries()

    expect(screen.getByText('Row 1 of 51')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Next' }))
    expect(mocks.latestFilters).toMatchObject({ offset: 50 })
    expect(screen.getAllByText('Library Two').length).toBeGreaterThan(0)
  })

  it('opens the inspector from the library name', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: /Library One/ }))

    expect(screen.getByRole('dialog', { name: 'Library One' })).toBeInTheDocument()
  })

  it('opens documents after loading the library', async () => {
    const user = userEvent.setup()
    const { router } = renderLibraries()
    await user.click(
      within(libraryRow(/Library One/)).getByRole('button', { name: 'Go to Documents' }),
    )

    await waitFor(() => {
      expect(mocks.loadLibrary).toHaveBeenCalledWith(readyRow.id)
    })
    expect(mocks.setActiveLibrary).toHaveBeenCalled()
    expect(router.state.location.pathname).toBe('/documents')
  })

  it('explains a failed documents navigation', async () => {
    const user = userEvent.setup()
    mocks.loadLibrary.mockRejectedValueOnce(new Error('library missing'))
    renderLibraries()
    await user.click(
      within(libraryRow(/Library One/)).getByRole('button', { name: 'Go to Documents' }),
    )

    await waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith(
        'This library is not available in the current document scope.',
      )
    })
  })

  it('navigates to AI configuration for the library', async () => {
    const user = userEvent.setup()
    const { router } = renderLibraries()
    await user.click(
      within(libraryRow(/Library One/)).getByRole('link', { name: 'Configure bindings' }),
    )

    expect(router.state.location.pathname).toBe('/admin/ai')
    expect(router.state.location.search).toBe(`?scope=library&lib=${readyRow.id}`)
  })

  it('honors a cancelled row delete confirmation', async () => {
    const user = userEvent.setup()
    renderLibraries()
    const remove = within(libraryRow(/Library One/)).getByRole('button', { name: 'Delete' })
    await user.click(remove)

    const confirm = screen.getByRole('dialog', { name: 'Delete library?' })
    expect(confirm).toHaveAccessibleDescription(/Library One/)
    expect(within(confirm).getByRole('button', { name: 'Cancel' })).toHaveFocus()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(remove).toHaveFocus())
    expect(mocks.deleteLibrary).not.toHaveBeenCalled()
  })

  it('deletes a library after confirmation', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: 'Delete' }))
    const confirm = screen.getByRole('dialog', { name: 'Delete library?' })
    expect(mocks.deleteLibrary).not.toHaveBeenCalled()
    await user.click(within(confirm).getByRole('button', { name: 'Delete' }))

    await waitFor(() => {
      expect(mocks.deleteLibrary).toHaveBeenCalledWith({
        libraryId: readyRow.id,
        workspaceId: workspace.id,
      })
    })
    expect(toast.success).toHaveBeenCalledWith('Deleted 1 library.')
  })

  it('lets the operator leave the pending deletion and keeps a different inspector open', async () => {
    const user = userEvent.setup()
    let finish!: () => void
    mocks.deleteLibrary.mockImplementationOnce(() => {
      mocks.deletingId = readyRow.id
      return new Promise<void>((resolve) => {
        finish = resolve
      })
    })
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: /Library One/ }))
    const editor = await screen.findByRole('dialog', { name: 'Library One' })
    await user.click(within(editor).getByRole('button', { name: 'Delete' }))
    const confirm = screen.getByRole('dialog', { name: 'Delete library?' })
    await user.click(within(confirm).getByRole('button', { name: 'Delete' }))
    const busy = within(editor).getByRole('button', { name: 'Deleting…' })
    await waitFor(() => expect(busy).toHaveFocus())
    await user.keyboard('{Enter}{Escape}')
    expect(mocks.deleteLibrary).toHaveBeenCalledOnce()
    await waitFor(() => expect(editor).not.toBeInTheDocument())
    await user.click(within(libraryRow(/Library Two/)).getByRole('button', { name: /Library Two/ }))
    const other = await screen.findByRole('dialog', { name: 'Library Two' })
    expect(within(other).getByRole('button', { name: 'Delete' })).toBeDisabled()
    mocks.deletingId = null
    await act(async () => finish())
    expect(other).toBeVisible()
    expect(toast.success).toHaveBeenCalledWith('Deleted 1 library.')
  })

  it('explains a failed library delete', async () => {
    const user = userEvent.setup()
    mocks.deleteLibrary.mockRejectedValueOnce(new Error('delete failed'))
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: 'Delete' }))
    await user.click(
      within(screen.getByRole('dialog', { name: 'Delete library?' })).getByRole('button', {
        name: 'Delete',
      }),
    )

    await waitFor(() => {
      expect(toast.error).toHaveBeenCalledWith(
        'Could not confirm deletion. Check the library list before trying again.',
      )
    })
  })

  it('only confirms closing a changed draft and retains it after an unsuccessful save', async () => {
    const user = userEvent.setup()
    mocks.saveSettings.mockRejectedValueOnce(new Error('write failed'))
    renderLibraries()
    const open = within(libraryRow(/Library One/)).getByRole('button', { name: /Library One/ })
    await user.click(open)
    const form = within(await screen.findByRole('dialog', { name: 'Library One' }))
    const save = form.getByRole('button', { name: 'Save' })
    const allow = within(form.getByRole('group', { name: 'Crawl selection' })).getByRole(
      'textbox',
      { name: 'Allow URLs' },
    )
    expect(save).toBeDisabled()
    await user.type(allow, '/reports')
    await user.click(save)
    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith('Failed to save library settings.'),
    )
    await user.click(form.getByRole('button', { name: 'Cancel' }))
    const discard = await screen.findByRole('dialog', { name: 'Unsaved changes' })
    expect(discard).toHaveAccessibleDescription(/Library One/)
    await user.click(within(discard).getByRole('button', { name: 'Cancel' }))
    expect(allow).toHaveValue('/reports')
    await user.clear(allow)
    expect(save).toBeDisabled()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(open).toHaveFocus())
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(mocks.saveSettings).toHaveBeenCalledTimes(1)
  })

  it('saves inspector settings', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: /Library One/ }))
    const dialog = await screen.findByRole('dialog', { name: 'Library One' })
    const save = within(dialog).getByRole('button', { name: 'Save' })
    const name = within(dialog).getByRole('textbox', { name: 'Display name' })
    const crawl = within(dialog).getByRole('group', { name: 'Crawl selection' })
    const allow = within(crawl).getByRole('textbox', { name: 'Allow URLs' })
    await user.clear(name)
    await user.type(name, '   ')
    await user.type(allow, '/docs/{Enter}regex:bad')
    await user.click(save)
    expect(name).toHaveFocus()
    expect(name).toHaveAccessibleDescription('Complete this field.')
    await user.type(name, 'Library One')
    await user.click(save)
    expect(allow).toHaveFocus()
    expect(allow).toHaveAccessibleDescription(/Line 2/)
    expect(mocks.saveSettings).not.toHaveBeenCalled()
    await user.clear(allow)
    await user.type(allow, '/docs/')
    await chooseOption(
      user,
      within(dialog).getByRole('combobox', { name: 'Lifecycle' }),
      'Archived',
    )
    await user.click(save)

    await waitFor(() => {
      expect(mocks.saveSettings).toHaveBeenCalledWith({
        libraryId: readyRow.id,
        draft: expect.objectContaining({
          lifecycleState: 'archived',
          webIngestPolicy: {
            crawlFilter: {
              allowPatterns: [{ kind: 'path_prefix', value: '/docs/' }],
              blockPatterns: [],
            },
            materializationFilter: catalogLibrary.webIngestPolicy.materializationFilter,
          },
        }),
      })
    })
    expect(toast.success).toHaveBeenCalledWith('Library settings saved.')
    expect(mocks.refreshSession).toHaveBeenCalled()
    await waitFor(() => expect(save).toBeDisabled())
    await user.keyboard('{Escape}')
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('only leaves a changed inspector for documents or bindings after explicit discard', async () => {
    const user = userEvent.setup()
    const { router } = renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: /Library One/ }))
    const inspector = within(await screen.findByRole('dialog', { name: 'Library One' }))
    const name = inspector.getByRole('textbox', { name: 'Display name' })
    await user.type(name, ' draft')
    const documents = inspector.getByRole('button', { name: 'Go to Documents' })
    await user.click(documents)
    const confirm = await screen.findByRole('dialog', { name: 'Unsaved changes' })
    await user.click(within(confirm).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(documents).toHaveFocus())
    expect(mocks.loadLibrary).not.toHaveBeenCalled()
    expect(name).toHaveValue('Library One draft')
    await user.click(inspector.getByRole('link', { name: 'Configure bindings' }))
    expect(router.state.location.pathname).toBe('/admin/libraries')
    await user.click(await screen.findByRole('button', { name: 'Close without saving' }))
    await screen.findByText('AI admin')
    expect(router.state.location.search).toBe(`?scope=library&lib=${readyRow.id}`)
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(mocks.saveSettings).not.toHaveBeenCalled()
  })

  it('exports a library snapshot', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: 'Back up' }))
    const dialog = await screen.findByRole('dialog', { name: 'Back up' })
    await user.click(within(dialog).getByRole('button', { name: 'Export library' }))

    expect(mocks.downloadLibrarySnapshot).toHaveBeenCalledWith(readyRow.id, [
      'library_data',
      'blobs',
    ])
    expect(toast.success).toHaveBeenCalledWith('Library backup download started.')
  })

  it('offers workspace export only in the shared backup dialog', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: /Library One/ }))
    const inspector = within(await screen.findByRole('dialog', { name: 'Library One' }))
    expect(inspector.queryByRole('button', { name: 'Export workspace' })).toBeNull()
    await user.click(inspector.getByRole('button', { name: 'Back up' }))
    const dialog = await screen.findByRole('dialog', { name: 'Back up' })
    expect(dialog).toHaveAccessibleDescription(expect.stringContaining(workspace.displayName))
    await user.click(within(dialog).getByRole('button', { name: 'Export workspace' }))
    expect(mocks.downloadWorkspaceSnapshot).toHaveBeenCalledWith(workspace.id, [
      'library_data',
      'blobs',
    ])
    expect(mocks.downloadLibrarySnapshot).not.toHaveBeenCalled()
  })

  it('distinguishes a completed restore from a failed session refresh', async () => {
    const user = userEvent.setup()
    mocks.refreshSession.mockRejectedValueOnce(new Error('session unavailable'))
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: 'Restore' }))
    const dialog = await screen.findByRole('dialog', { name: 'Restore' })
    const target = within(dialog).getByRole('combobox', { name: 'Restore target' })
    const mode = within(dialog).getByRole('combobox', { name: 'If data already exists' })
    expect(target).toHaveTextContent('Library: Library One')
    expect(mode).toHaveTextContent('Stop the restore')
    await chooseOption(user, target, `Workspace: ${workspace.displayName}`)
    await chooseOption(user, mode, 'Replace existing data')
    expect(within(dialog).getByRole('alert')).toHaveTextContent(workspace.displayName)
    await chooseOption(user, target, 'Library: Library One')
    expect(within(dialog).queryByRole('alert')).toBeNull()
    expect(mode).toHaveTextContent('Stop the restore')
    const file = new File(['archive'], 'library.tar.zst', { type: 'application/zstd' })
    await user.upload(within(dialog).getByLabelText('Choose snapshot archive'), file)
    await user.click(within(dialog).getByRole('button', { name: 'Restore' }))

    await waitFor(() => {
      expect(mocks.restoreSnapshot).toHaveBeenCalledWith(
        expect.objectContaining({
          file,
          libraryId: readyRow.id,
          overwrite: 'reject',
          scope: 'library',
          workspaceId: workspace.id,
        }),
      )
    })
    expect(toast.success).toHaveBeenCalledWith('Library restore completed.')
    await waitFor(() =>
      expect(toast.warning).toHaveBeenCalledWith(
        'Could not refresh the available libraries. Reload the page.',
      ),
    )
    expect(toast.error).not.toHaveBeenCalled()
    expect(mocks.restoreSnapshot).toHaveBeenCalledOnce()
    expect(dialog).not.toBeInTheDocument()
  })

  it('closes the inspector', async () => {
    const user = userEvent.setup()
    renderLibraries()
    await user.click(within(libraryRow(/Library One/)).getByRole('button', { name: /Library One/ }))
    const dialog = await screen.findByRole('dialog', { name: 'Library One' })
    await user.click(within(dialog).getByRole('button', { name: 'Close' }))

    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Library One' })).not.toBeInTheDocument()
    })
  })
})
