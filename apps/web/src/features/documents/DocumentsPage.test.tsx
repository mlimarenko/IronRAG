import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, Route, Routes, useLocation, useNavigate } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { DocumentItem, Library, Workspace } from '@/shared/types'

import DocumentsPage from './DocumentsPage'

// The page owns composition, permissions, the page-level queries and the URL
// contract. Everything that fetches is faked at its existing hook boundary;
// the child panels (DocumentList, UploadDialog, WebIngestPanel) and the upload
// queue controller are the real ones, each already covered by its own test.
const mocks = vi.hoisted(() => {
  const app: {
    activeLibrary: Library | null
    activeWorkspace: Workspace | null
    workspaces: Workspace[]
    libraries: Library[]
    locale: 'en'
    user: { id: string; role: 'admin' | 'operator' | 'viewer' }
  } = {
    activeLibrary: null,
    activeWorkspace: null,
    workspaces: [],
    libraries: [],
    locale: 'en',
    user: { id: 'principal-1', role: 'admin' },
  }
  return {
    app,
    documents: {} as ReturnType<typeof stubDocuments>,
    list: {} as ReturnType<typeof stubList>,
    web: {} as ReturnType<typeof stubWebIngest>,
  }
})

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => mocks.app,
}))

// LibraryRequired admits exactly the role `AdminLayout` admits, and the
// preferences provider lives in the shell this page renders without.
vi.mock('@/app/preferences-context', () => ({
  usePreferences: () => ({ role: 'admin' }),
}))

vi.mock('./components/documents-page/useDocumentsQueries', () => ({
  useDocumentsQueries: () => mocks.documents,
}))

vi.mock('./components/documents-page/useDocumentsListController', () => ({
  useDocumentsListController: () => mocks.list,
}))

vi.mock('./components/documents-page/useWebIngestController', () => ({
  useWebIngestController: () => mocks.web,
}))

// The panel and its dialog are covered by WebIngestPanel.test.tsx; here the page
// only has to decide which panel is mounted and with which permission.
vi.mock('./WebIngestPanel', () => ({
  WebIngestPanel: ({ canWrite }: { canWrite: boolean }) => (
    <div>{`web panel canWrite=${String(canWrite)}`}</div>
  ),
}))

function buildLibrary(overrides: Partial<Library> = {}): Library {
  return {
    id: 'library-1',
    workspaceId: 'workspace-1',
    name: 'Example library',
    createdAt: '2026-01-01T00:00:00Z',
    includeDocumentHintInMcpAnswers: false,
    ingestionReady: true,
    queryReady: true,
    missingBindingPurposes: [],
    ...overrides,
  }
}

function buildDocument(overrides: Partial<DocumentItem> = {}): DocumentItem {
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
  }
}

function stubNavigation() {
  return {
    previous: { status: 'unavailable' as const },
    next: { status: 'unavailable' as const },
    pending: null,
    error: null,
    goToPrevious: vi.fn(),
    goToNext: vi.fn(),
    cancelPending: vi.fn(),
  }
}

function stubDocuments(overrides: Record<string, unknown> = {}) {
  return {
    activateListPollGrace: vi.fn(),
    clearSelectedDoc: vi.fn(),
    debouncedSearch: '',
    documentNavigation: stubNavigation(),
    errorMessage: (_error: unknown, fallback: string) => fallback,
    fetchSelectedDetail: vi.fn(async () => {}),
    filteredTotal: null as number | null,
    // An all-zero ledger, so the cost strip starts hidden.
    libraryCost: 0 as number | null,
    libraryCostCoverage: null,
    libraryCostFreshness: null,
    libraryCostSummary: null,
    libraryUnpricedCalls: 0 as number | null,
    loadError: null as string | null,
    loadFirstPage: vi.fn(async () => {}),
    isLoading: false,
    isScopePending: false,
    items: [] as DocumentItem[],
    pagination: {
      canNext: false,
      canPrevious: false,
      onNext: vi.fn(),
      onPrevious: vi.fn(),
      shown: null,
    },
    refreshWebRuns: vi.fn(async () => {}),
    searchDerivation: {
      search: '',
      searchStatus: [] as string[],
      normalizedSearch: null,
      searchRanges: null,
    },
    selectDoc: vi.fn(),
    selectedDoc: null as DocumentItem | null,
    serverFacets: {
      page: () => undefined,
      onOpen: vi.fn(),
      onSearch: vi.fn(),
      onLoadMore: vi.fn(),
    },
    snapshotAt: null as string | null,
    sortBy: 'uploaded_at',
    sortOrder: 'desc',
    webRuns: [] as Array<Record<string, unknown>>,
    webRunsFailed: false,
    webRunsRefreshing: false,
    workspaceCost: 0 as number | null,
    workspaceCostCoverage: null,
    workspaceCostFreshness: null,
    workspaceCostSummary: null,
    workspaceUnpricedCalls: 0 as number | null,
    ...overrides,
  }
}

function stubList() {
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
  }
}

function stubWebIngest() {
  return {
    openCreateDialog: vi.fn(),
    refreshWebRuns: vi.fn(async () => {}),
    webRuns: [] as Array<Record<string, unknown>>,
  }
}

function HistoryControls() {
  const navigate = useNavigate()
  const location = useLocation()
  return (
    <>
      <button onClick={() => navigate(-1)}>Back</button>
      <output data-testid="location">{location.search}</output>
    </>
  )
}

function renderPage(initialEntry = '/documents', historyControls = false) {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <MemoryRouter initialEntries={[initialEntry]}>
        {historyControls && <HistoryControls />}
        <Routes>
          <Route path="/documents" element={<DocumentsPage />} />
          <Route path="/admin/ai" element={<h1>AI settings</h1>} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  )
}

beforeEach(async () => {
  mocks.app.activeLibrary = null
  mocks.app.libraries = []
  mocks.app.user.role = 'admin'
  mocks.documents = stubDocuments()
  mocks.list = stubList()
  mocks.web = stubWebIngest()
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe('DocumentsPage without a library', () => {
  it('links an administrator to Libraries instead of showing an empty document list', () => {
    renderPage()

    expect(screen.getByRole('heading', { level: 1, name: 'Documents' })).toBeInTheDocument()
    expect(screen.getByText('No libraries available')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Go to Libraries' })).toHaveAttribute(
      'href',
      '/admin/libraries',
    )
    expect(screen.queryByRole('tablist')).not.toBeInTheDocument()
  })
})

describe('DocumentsPage for an empty library', () => {
  beforeEach(() => {
    mocks.app.activeLibrary = buildLibrary()
    mocks.app.libraries = [buildLibrary()]
    mocks.documents = stubDocuments({ filteredTotal: 0 })
  })

  it('opens the file picker from a single upload action above the empty list', async () => {
    const filePicker = vi.spyOn(HTMLInputElement.prototype, 'click')
    renderPage()

    expect(screen.getByRole('heading', { level: 1, name: 'Documents' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: 'List' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('tab', { name: 'Web Ingest' })).toBeInTheDocument()
    expect(screen.getByText('No documents yet')).toBeInTheDocument()

    const upload = screen.getByRole('button', { name: 'Upload documents' })
    expect(screen.getByRole('tabpanel').querySelector('button')).toBeNull()
    expect(screen.getAllByRole('button')).toHaveLength(2)
    await userEvent.setup().click(upload)
    expect(filePicker).toHaveBeenCalledTimes(1)

    await userEvent.setup().click(screen.getByRole('button', { name: 'Refresh' }))
    expect(mocks.documents.loadFirstPage).toHaveBeenCalledTimes(1)

    filePicker.mockRestore()
  })

  it('offers no upload affordance to a viewer who cannot upload', () => {
    mocks.app.user.role = 'viewer'
    renderPage()

    expect(screen.getByText('No documents yet')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Upload documents' })).not.toBeInTheDocument()
    expect(screen.getAllByRole('button')).toHaveLength(1)
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeInTheDocument()
  })
})

describe('DocumentsPage for a populated library', () => {
  beforeEach(() => {
    mocks.app.activeLibrary = buildLibrary()
    mocks.app.libraries = [buildLibrary()]
    mocks.documents = stubDocuments({
      filteredTotal: 1,
      items: [buildDocument()],
    })
  })

  it('renders the document list instead of the empty state', () => {
    renderPage()

    expect(screen.getByText('handbook.txt')).toBeInTheDocument()
    expect(screen.queryByText('No documents yet')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Upload documents' })).toBeEnabled()
  })

  it('carries the page-level cost decision into the list wrapper', () => {
    const { container } = renderPage()
    expect(container.querySelector('[role="tabpanel"]:not([hidden]) > div')?.className).toContain(
      '[&>.cost-strip]:hidden',
    )
  })

  it('keeps the cost strip visible once the library reports spend', () => {
    mocks.documents.libraryCost = 12.5
    const { container } = renderPage()
    expect(container.querySelector('[role="tabpanel"]:not([hidden]) > div')).not.toHaveClass(
      '[&>.cost-strip]:hidden',
    )
  })

  it('warns that upload is unavailable and routes to the binding screen', async () => {
    mocks.app.activeLibrary = buildLibrary({ ingestionReady: false })
    mocks.app.libraries = [buildLibrary({ ingestionReady: false })]
    renderPage()

    const warning = screen.getByRole('alert')
    expect(warning).toHaveTextContent('Document upload unavailable')
    expect(warning).toHaveTextContent('Choose models for document processing.')
    expect(screen.getByRole('button', { name: 'Upload documents' })).toBeDisabled()

    const configure = screen.getByRole('link', { name: 'Configure bindings' })
    expect(configure).toHaveAttribute('href', '/admin/ai?scope=library&lib=library-1')
    await userEvent.setup().click(configure)
    expect(screen.getByRole('heading', { name: 'AI settings' })).toBeInTheDocument()
  })

  it('explains unavailable uploads without sending operators to an admin screen', () => {
    mocks.app.activeLibrary = buildLibrary({ ingestionReady: false })
    mocks.app.user.role = 'operator'
    renderPage()

    expect(screen.getByRole('alert')).toHaveTextContent('Document upload unavailable')
    expect(screen.getByRole('button', { name: 'Upload documents' })).toBeDisabled()
    expect(screen.getByRole('alert')).toHaveTextContent('Ask an administrator')
    expect(screen.queryByRole('link', { name: 'Configure bindings' })).not.toBeInTheDocument()
  })
})

describe('DocumentsPage web ingest tab', () => {
  beforeEach(() => {
    mocks.app.activeLibrary = buildLibrary()
    mocks.app.libraries = [buildLibrary()]
    mocks.app.user.role = 'operator'
  })

  it('swaps the header actions for the web run actions and refreshes runs', async () => {
    renderPage()

    await userEvent.setup().click(screen.getByRole('tab', { name: 'Web Ingest' }))
    expect(screen.getByRole('tab', { name: 'Web Ingest' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.queryByRole('button', { name: 'Upload documents' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Add link' })).toBeInTheDocument()
    expect(screen.getByText('web panel canWrite=true')).toBeInTheDocument()

    await userEvent.setup().click(screen.getByRole('button', { name: 'Refresh' }))
    expect(mocks.web.refreshWebRuns).toHaveBeenCalledTimes(1)
    expect(mocks.documents.loadFirstPage).not.toHaveBeenCalled()
  })

  it('restores the view through the URL and Back without losing list context', async () => {
    const user = userEvent.setup()
    const filters = JSON.stringify({ file_type: ['string:text/plain'] })
    const params = new URLSearchParams({ filters, snapshotAt: '2026-12-12T12:00:00Z' })
    renderPage(`/documents?${params}`, true)

    await user.click(screen.getByRole('tab', { name: 'Web Ingest' }))
    expect(screen.getByRole('tab', { name: 'Web Ingest' })).toHaveAttribute('aria-selected', 'true')
    let location = new URLSearchParams(screen.getByTestId('location').textContent)
    expect(location.get('tab')).toBe('web')
    expect(location.get('filters')).toBe(filters)
    expect(location.get('snapshotAt')).toBe('2026-12-12T12:00:00Z')

    await user.click(screen.getByRole('button', { name: 'Back' }))
    expect(screen.getByRole('tab', { name: 'List' })).toHaveAttribute('aria-selected', 'true')
    location = new URLSearchParams(screen.getByTestId('location').textContent)
    expect(location.get('filters')).toBe(filters)
    expect(location.get('snapshotAt')).toBe('2026-12-12T12:00:00Z')
  })

  it('opens a shared web ingest view directly', () => {
    renderPage('/documents?tab=web')
    expect(screen.getByRole('tab', { name: 'Web Ingest' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByText('web panel canWrite=true')).toBeInTheDocument()
  })
})

describe('DocumentsPage inspector row focus', () => {
  beforeEach(() => {
    mocks.app.activeLibrary = buildLibrary()
    mocks.app.libraries = [buildLibrary()]
  })

  it('returns focus to the row of the selected document when the inspector closes', async () => {
    const selected = buildDocument({ id: 'doc-2', fileName: 'second.txt' })
    mocks.documents = stubDocuments({
      filteredTotal: 2,
      items: [buildDocument(), selected],
      selectedDoc: selected,
      selectedDocumentId: selected.id,
    })
    renderPage()

    const row = screen.getByRole('row', { name: /second\.txt/ })
    const opener = row.querySelector<HTMLButtonElement>('[data-slot="row-opener"]')
    expect(opener).not.toBeNull()
    expect(screen.getByRole('dialog', { name: 'Document inspector' })).toBeInTheDocument()

    await userEvent.setup().keyboard('{Escape}')
    expect(opener).toHaveFocus()
    expect(mocks.documents.clearSelectedDoc).toHaveBeenCalledOnce()
  })

  it('asks before replacing a dirty hint draft when a row is chosen', async () => {
    const user = userEvent.setup()
    const first = {
      ...buildDocument({ id: 'doc-1', fileName: 'first.txt' }),
      hintBase: { revisionId: 'revision-1', documentHint: 'old' },
    }
    const second = buildDocument({ id: 'doc-2', fileName: 'second.txt' })
    mocks.documents = stubDocuments({
      filteredTotal: 2,
      items: [first, second],
      selectedDoc: first,
      selectedDocumentId: first.id,
    })
    renderPage()
    await user.click(screen.getByRole('button', { name: 'Edit hint' }))
    const draft = screen.getByRole('textbox', { name: /Assistant hint/ })
    await user.type(draft, ' draft')
    const opener = screen
      .getByRole('row', { name: /second\.txt/ })
      .querySelector<HTMLButtonElement>('[data-slot="row-opener"]')!
    await user.click(opener)

    let dialog = screen.getByRole('dialog', { name: 'Unsaved changes' })
    expect(mocks.documents.selectDoc).not.toHaveBeenCalled()
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(mocks.documents.selectDoc).not.toHaveBeenCalled()
    expect(screen.getByRole('textbox', { name: /Assistant hint/ })).toHaveValue('old draft')

    await user.click(opener)
    dialog = screen.getByRole('dialog', { name: 'Unsaved changes' })
    await user.click(within(dialog).getByRole('button', { name: 'Close without saving' }))
    expect(mocks.documents.selectDoc).toHaveBeenCalledExactlyOnceWith(second)
  })
})

describe('DocumentsPage upload drop target', () => {
  beforeEach(() => {
    mocks.app.activeLibrary = buildLibrary()
    mocks.app.libraries = [buildLibrary()]
    mocks.documents = stubDocuments({ filteredTotal: 0 })
  })

  it('shows the drop overlay only while files are over a ready library', () => {
    const { container } = renderPage()
    const page = container.querySelector('.documents-page')
    expect(page).not.toBeNull()

    fireEvent.dragOver(page!)
    expect(screen.getByText('Drop files to upload')).toBeInTheDocument()

    fireEvent.dragLeave(page!)
    expect(screen.queryByText('Drop files to upload')).not.toBeInTheDocument()
  })

  it('opens the upload dialog with the dropped file count', () => {
    const { container } = renderPage()
    const page = container.querySelector('.documents-page')

    fireEvent.drop(page!, {
      dataTransfer: { files: [new File(['content'], 'handbook.txt', { type: 'text/plain' })] },
    })

    expect(screen.getByRole('dialog', { name: 'Upload documents' })).toBeInTheDocument()
    expect(screen.getByText('1 file selected')).toBeInTheDocument()
  })

  it('stops at the duplicate dialog and opens the existing document instead of uploading', async () => {
    mocks.documents = stubDocuments({
      filteredTotal: 1,
      items: [buildDocument()],
    })
    const { container } = renderPage()
    const page = container.querySelector('.documents-page')

    fireEvent.drop(page!, {
      dataTransfer: { files: [new File(['content'], 'handbook.txt', { type: 'text/plain' })] },
    })

    await userEvent.setup().click(screen.getByRole('button', { name: 'Upload' }))

    expect(screen.getByRole('dialog', { name: 'File already exists' })).toBeInTheDocument()
    expect(
      screen.getByText('A document named "handbook.txt" already exists in this library.'),
    ).toBeInTheDocument()

    await userEvent.setup().click(screen.getByRole('button', { name: 'Open existing' }))
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'File already exists' })).not.toBeInTheDocument(),
    )
    expect(mocks.documents.loadFirstPage).toHaveBeenCalledTimes(1)
  })

  it('ignores a drop when the library cannot ingest', () => {
    mocks.app.activeLibrary = buildLibrary({ ingestionReady: false })
    mocks.app.libraries = [buildLibrary({ ingestionReady: false })]
    const { container } = renderPage()
    const page = container.querySelector('.documents-page')

    fireEvent.dragOver(page!)
    expect(screen.queryByText('Drop files to upload')).not.toBeInTheDocument()
  })
})
