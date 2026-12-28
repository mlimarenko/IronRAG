import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ScopeSwitcherContext } from '@/app/scope-switcher-context'
import { GraphPreparationError, type GraphTopologyProgress } from '@/shared/api/knowledge'
import { ApiError } from '@/shared/api/runtime'
import i18n from '@/shared/i18n'
import GraphPage from './GraphPage'

const mocks = vi.hoisted(() => ({
  app: {
    activeLibrary: { id: 'library-1', name: 'Library' },
    libraries: [{ id: 'library-1', name: 'Library' }],
    locale: 'en',
  },
  getGraphTopology: vi.fn(),
  getPreview: vi.fn(),
  getSummary: vi.fn(),
  getEntity: vi.fn(),
  getDocument: vi.fn(),
}))

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => mocks.app,
}))

// Rendered without the shell, so the preferences bridge has to be stood up for
// the empty-state picker that reads the admission role.
vi.mock('@/app/preferences-context', () => ({
  usePreferences: () => ({ role: 'admin' }),
}))

vi.mock('@/shared/api', () => ({
  knowledgeApi: { getGraphTopology: mocks.getGraphTopology },
  queries: {
    getKnowledgeGraphPreviewOptions: ({ path }: { path: { libraryId: string } }) => ({
      queryKey: ['graph-preview', path.libraryId],
      queryFn: mocks.getPreview,
    }),
    getKnowledgeLibrarySummaryOptions: ({ path }: { path: { libraryId: string } }) => ({
      queryKey: ['graph-summary', path.libraryId],
      queryFn: mocks.getSummary,
    }),
    getKnowledgeEntityOptions: ({ path }: { path: { libraryId: string; entityId: string } }) => ({
      queryKey: ['graph-entity', path.libraryId, path.entityId],
      queryFn: () => mocks.getEntity(path.entityId),
    }),
    getContentDocumentOptions: ({ path }: { path: { documentId: string } }) => ({
      queryKey: ['graph-document', path.documentId],
      queryFn: () => mocks.getDocument(path.documentId),
    }),
  },
}))

vi.mock('./GraphCanvas', () => ({
  GraphCanvas: ({
    nodes,
    layout,
  }: {
    nodes: Array<{ id: string; label: string }>
    layout: string
  }) => (
    <div data-testid="graph-canvas" data-layout={layout}>
      {nodes.map((node) => node.label).join(', ')}
    </div>
  ),
}))

function renderGraph(initialEntry = '/graph') {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } },
  })

  function Wrapper({ children }: Readonly<{ children: ReactNode }>) {
    return (
      <QueryClientProvider client={queryClient}>
        <MemoryRouter initialEntries={[initialEntry]}>{children}</MemoryRouter>
      </QueryClientProvider>
    )
  }

  return render(<GraphPage />, { wrapper: Wrapper })
}

const readySummary = {
  documentCountsByStatus: {},
  edgeCount: 1,
  graphReadyDocumentCount: 1,
  graphSparseDocumentCount: 0,
  latestGeneration: {
    id: 'generation-1',
    library_id: 'library-1',
    generation_kind: 'library',
    generation_state: 'graph_ready',
    created_at: '2026-08-09T00:00:00Z',
  },
  libraryId: 'library-1',
  nodeCount: 2,
  typedFactDocumentCount: 1,
  updatedAt: '2026-08-09T00:00:00Z',
}

const topology = {
  documents: [{ documentId: 'document-1', title: 'Runbook' }],
  entities: [
    {
      entityId: 'entity-1',
      canonicalLabel: 'Pipeline',
      entityType: 'concept',
      supportCount: 2,
      entityState: 'active',
      aliases: [],
    },
  ],
  relations: [],
  documentLinks: [{ documentId: 'document-1', targetNodeId: 'entity-1', supportCount: 1 }],
}

describe('GraphPage', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.app.activeLibrary = { id: 'library-1', name: 'Library' }
    mocks.getSummary.mockResolvedValue(readySummary)
    mocks.getGraphTopology.mockResolvedValue(topology)
    mocks.getPreview.mockResolvedValue({ nodes: [], edges: [] })
    mocks.getEntity.mockResolvedValue({
      entity: {
        entityId: 'entity-1',
        canonicalLabel: 'Pipeline',
        entityType: 'concept',
        entityState: 'active',
        supportCount: 2,
        aliases: [],
      },
      supportingEvidence: [],
    })
    mocks.getDocument.mockResolvedValue({})
  })

  it('renders the graph when the summary response omits document counts', async () => {
    mocks.getSummary.mockResolvedValue({})

    renderGraph()

    expect(await screen.findByTestId('graph-canvas')).toHaveTextContent('Pipeline')
  })

  it('explains partial coverage and links to all uncovered ready documents', async () => {
    mocks.getSummary.mockResolvedValue({
      ...readySummary,
      graphStatus: 'partial',
      documentCountsByStatus: { ready: 350, queued: 17 },
      graphReadyDocumentCount: 348,
      graphSparseDocumentCount: 1,
    })
    renderGraph()
    await screen.findByTestId('graph-canvas')
    expect(screen.getByRole('link', { name: 'Missing links: 2' })).toHaveAttribute(
      'href',
      '/documents?status=graphgap',
    )
    expect(screen.getByTestId('graph-canvas')).toBeInTheDocument()
  })

  it.each([
    ['ready', 'Ready'],
    ['stale', 'Stale'],
  ])('shows stream progress separately from the %s snapshot status', async (status, badge) => {
    let resolve!: (value: typeof topology) => void
    mocks.getSummary.mockResolvedValue({ ...readySummary, graphStatus: status })
    mocks.getGraphTopology.mockImplementationOnce(
      () =>
        new Promise((complete) => {
          resolve = complete
        }),
    )

    renderGraph()

    expect(await screen.findByText(badge)).toBeInTheDocument()
    expect(screen.getByText('Loading graph')).toBeInTheDocument()
    expect(screen.queryByRole('progressbar')).not.toBeInTheDocument()

    const report = mocks.getGraphTopology.mock.calls[0]![1].onProgress as (
      progress: GraphTopologyProgress,
    ) => void
    const received = { nodesLoaded: 2, edgesLoaded: 0, expectedNodes: 2, expectedEdges: 1 }
    act(() => report(received))
    expect(screen.getByText('2 / 2 nodes')).toBeInTheDocument()
    expect(screen.getByText('0 / 1 edges')).toBeInTheDocument()
    expect(screen.getByRole('progressbar')).toHaveValue((2 / 3) * 100)

    act(() => report({ ...received, edgesLoaded: 1 }))
    expect(screen.getByText('Verifying graph snapshot')).toBeInTheDocument()
    expect(screen.queryByTestId('graph-canvas')).not.toBeInTheDocument()

    await act(async () => resolve(topology))
    expect(screen.getByTestId('graph-canvas')).toHaveTextContent('Pipeline')
    expect(screen.getByText(badge)).toBeInTheDocument()
    expect(screen.queryByText('Verifying graph snapshot')).not.toBeInTheDocument()
  })

  it('draws the complete snapshot without claiming readiness before the library status arrives', async () => {
    let resolveSummary!: (summary: typeof readySummary & { graphStatus: 'stale' }) => void
    mocks.getSummary.mockImplementationOnce(
      () =>
        new Promise((complete) => {
          resolveSummary = complete
        }),
    )
    renderGraph()

    expect(await screen.findByTestId('graph-canvas')).toHaveTextContent('Pipeline')
    expect(screen.queryByText('Ready', { exact: true })).not.toBeInTheDocument()
    expect(screen.queryByText('2 nodes', { exact: true })).not.toBeInTheDocument()

    await act(async () => resolveSummary({ ...readySummary, graphStatus: 'stale' }))
    expect(await screen.findByText('Stale', { exact: true })).toBeInTheDocument()
    expect(screen.getByTestId('graph-canvas')).toHaveTextContent('Pipeline')
    expect(mocks.getGraphTopology).toHaveBeenCalledOnce()
  })

  it('aborts the previous library request and the active request on unmount', async () => {
    mocks.getGraphTopology.mockImplementation(() => new Promise(() => undefined))
    const view = renderGraph()
    await waitFor(() => expect(mocks.getGraphTopology).toHaveBeenCalledTimes(1))
    const first = mocks.getGraphTopology.mock.calls[0]![1].signal as AbortSignal
    expect(first.aborted).toBe(false)
    mocks.app.activeLibrary = { id: 'library-2', name: 'Other' }
    view.rerender(<GraphPage />)
    await waitFor(() => expect(mocks.getGraphTopology).toHaveBeenCalledTimes(2))
    expect(first.aborted).toBe(true)
    const second = mocks.getGraphTopology.mock.calls[1]![1].signal as AbortSignal
    expect(second.aborted).toBe(false)
    view.unmount()
    expect(second.aborted).toBe(true)
  })

  it('does not install a result from the previous library after navigation', async () => {
    let resolvePrevious!: (value: typeof topology) => void
    mocks.getGraphTopology.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolvePrevious = resolve
        }),
    )
    const view = renderGraph()
    await waitFor(() => expect(mocks.getGraphTopology).toHaveBeenCalledTimes(1))
    mocks.app.activeLibrary = { id: 'library-2', name: 'Other' }
    view.rerender(<GraphPage />)
    expect(await screen.findByTestId('graph-canvas')).toHaveTextContent('Pipeline')
    await act(async () =>
      resolvePrevious({
        ...topology,
        entities: [{ ...topology.entities[0]!, canonicalLabel: 'Obsolete' }],
      }),
    )
    expect(screen.getByTestId('graph-canvas')).not.toHaveTextContent('Obsolete')
  })

  it('shows live relations during processing and replaces them after a superseded build', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    try {
      mocks.getGraphTopology.mockRejectedValueOnce(new GraphPreparationError('superseded'))
      mocks.getPreview.mockResolvedValue({
        nodes: [
          { id: 'a', label: 'Preview A', nodeType: 'concept' },
          { id: 'b', label: 'Preview B', nodeType: 'concept' },
        ],
        edges: [{ fromNodeId: 'a', toNodeId: 'b', relationType: 'uses', supportCount: 2 }],
      })
      renderGraph()
      await act(() => vi.advanceTimersByTimeAsync(100))
      expect(screen.getByTestId('graph-canvas')).toHaveTextContent('Preview A, Preview B')
      expect(screen.queryByRole('alert')).toBeNull()
      expect(mocks.getGraphTopology).toHaveBeenCalledTimes(1)
      await act(() => vi.advanceTimersByTimeAsync(15000))
      expect(screen.getByTestId('graph-canvas')).toHaveTextContent('Pipeline')
      expect(screen.queryByText(/Showing part/)).toBeNull()
      expect(mocks.getGraphTopology).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it('keeps the preview when a download breaks but clears it on denial', async () => {
    mocks.getSummary.mockResolvedValue({ ...readySummary, graphStatus: 'stale' })
    mocks.getPreview.mockResolvedValue({
      nodes: [{ id: 'a', label: 'Preview A', nodeType: 'concept' }],
      edges: [],
    })
    mocks.getGraphTopology
      .mockRejectedValueOnce(new TypeError('network error'))
      .mockRejectedValueOnce(new ApiError(403, {}))
    renderGraph()
    expect(await screen.findByTestId('graph-canvas')).toHaveTextContent('Preview A')
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    await screen.findByRole('alert')
    expect(screen.queryByTestId('graph-canvas')).toBeNull()
    mocks.getGraphTopology.mockImplementationOnce(() => new Promise(() => undefined))
    mocks.getPreview.mockImplementationOnce(() => new Promise(() => undefined))
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    await waitFor(() => expect(mocks.getPreview).toHaveBeenCalledTimes(2))
    expect(screen.queryByTestId('graph-canvas')).toBeNull()
  })

  it('shows a terminal preparation error and retries only on request', async () => {
    mocks.getSummary.mockResolvedValue({ ...readySummary, graphStatus: 'stale' })
    mocks.getGraphTopology.mockRejectedValueOnce(new GraphPreparationError('expired'))
    renderGraph()
    expect(await screen.findByRole('alert')).toHaveTextContent('Graph preparation expired')
    expect(await screen.findByText('Stale')).toBeInTheDocument()
    expect(mocks.getGraphTopology).toHaveBeenCalledTimes(1)
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    expect(await screen.findByTestId('graph-canvas')).toHaveTextContent('Pipeline')
    expect(mocks.getGraphTopology).toHaveBeenCalledTimes(2)
  })

  it('shows a localized failure rather than a parser error', async () => {
    await i18n.changeLanguage('ru')
    try {
      mocks.getGraphTopology.mockRejectedValueOnce(new Error('Invalid graph terminal counts'))
      renderGraph()
      const alert = await screen.findByRole('alert')
      expect(alert).toHaveTextContent('Не удалось загрузить граф')
      expect(alert).not.toHaveTextContent('Invalid graph terminal counts')
    } finally {
      await act(() => i18n.changeLanguage('en'))
    }
  })

  it('opens a deep-linked entity and fetches its real detail', async () => {
    renderGraph('/graph?nodeId=entity-1')

    expect(await screen.findByTestId('graph-canvas')).toHaveTextContent('Pipeline')
    await waitFor(() => expect(mocks.getEntity).toHaveBeenCalledWith('entity-1'))
    expect(await screen.findByRole('complementary', { name: 'Selected node' })).toHaveTextContent(
      'Pipeline',
    )
  })

  it('closes the selected-node inspector with Escape without a dimming dialog', async () => {
    renderGraph('/graph?nodeId=entity-1')

    expect(await screen.findByRole('complementary', { name: 'Selected node' })).toBeInTheDocument()
    await userEvent.setup().keyboard('{Escape}')
    await waitFor(() => {
      expect(screen.queryByRole('complementary', { name: 'Selected node' })).toBeNull()
    })
  })

  it('uses the force-directed layout by default and allows a manual override', async () => {
    renderGraph()

    const canvas = await screen.findByTestId('graph-canvas')
    expect(canvas).toHaveAttribute('data-layout', 'force')

    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: 'Next layout' }))
    expect(canvas).toHaveAttribute('data-layout', 'hubs')
    await user.click(screen.getByRole('button', { name: 'Previous layout' }))
    expect(canvas).toHaveAttribute('data-layout', 'force')
    await user.keyboard('{ArrowLeft}')
    expect(canvas).toHaveAttribute('data-layout', 'clusters')
  })

  it('does not mark an empty memory with a success tick', async () => {
    mocks.getSummary.mockResolvedValue({ ...readySummary, nodeCount: 0, edgeCount: 0 })
    mocks.getGraphTopology.mockResolvedValue({
      documents: [],
      entities: [],
      relations: [],
      documentLinks: [],
    })

    const { container } = renderGraph()

    expect(await screen.findByText('No connections yet')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Go to Documents' })).toHaveAttribute(
      'href',
      '/documents',
    )
    // A checkmark beside "nothing here yet" reads as "all good" on a screen
    // that has nothing to show.
    const card = container.querySelector('.state-card')
    expect(card?.querySelector('svg.lucide-check')).toBeNull()
    expect(card?.querySelector('svg')).not.toBeNull()
  })
})

describe('GraphPage without a selected library', () => {
  beforeEach(() => {
    mocks.app.activeLibrary = null as unknown as { id: string; name: string }
  })

  afterEach(() => {
    mocks.app.activeLibrary = { id: 'library-1', name: 'Library' }
  })

  it('offers the picker that resolves the state instead of only naming it', () => {
    const opener = vi.fn()

    render(
      <MemoryRouter>
        <ScopeSwitcherContext.Provider value={{ openScopeSwitcher: opener }}>
          <GraphPage />
        </ScopeSwitcherContext.Provider>
      </MemoryRouter>,
    )

    // Telling a first-time reader to "select a library" while showing nothing
    // that selects one is a dead end: the picker lives in the shell top bar,
    // and this screen could not reach it.
    const choose = screen.getByRole('button', { name: 'Choose a library' })
    fireEvent.click(choose)
    expect(opener).toHaveBeenCalledTimes(1)
  })

  it('offers no picker it cannot open when rendered outside the shell', () => {
    render(
      <MemoryRouter>
        <GraphPage />
      </MemoryRouter>,
    )

    expect(screen.getByText('No library selected')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Choose a library' })).not.toBeInTheDocument()
  })
})
