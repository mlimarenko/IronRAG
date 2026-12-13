import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { WebIngestRunListItem, WebIngestRunPageItem } from '@/shared/api'
import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'

import { WebRunDetails } from './WebRunDetails'

const mocks = vi.hoisted(() => ({
  listPages: vi.fn(),
}))

vi.mock('@/shared/api', () => ({
  queries: {
    listContentWebIngestRunPagesOptions: ({ path }: { path: { runId: string } }) => ({
      queryFn: () => mocks.listPages(path.runId),
      queryKey: ['web-run-pages', path.runId],
    }),
  },
}))

const run: WebIngestRunListItem = {
  boundaryPolicy: 'same_host',
  counts: {
    blocked: 0,
    canceled: 0,
    discovered: 1,
    duplicates: 0,
    eligible: 1,
    excluded: 0,
    failed: 0,
    processed: 1,
    processing: 0,
    queued: 0,
  },
  crawlFilter: { allowPatterns: [], blockPatterns: [] },
  lastActivityAt: '2026-08-11T08:00:00Z',
  libraryId: 'library-1',
  materializationFilter: { allowPatterns: [], blockPatterns: [] },
  maxDepth: 3,
  maxPages: 100,
  mode: 'recursive_crawl',
  runId: 'run-1',
  runState: 'completed',
  seedUrl: 'https://example.test/docs',
}

function page(overrides: Partial<WebIngestRunPageItem> = {}): WebIngestRunPageItem {
  return {
    candidateId: 'candidate-1',
    candidateState: 'excluded',
    classificationReason: 'url_filter',
    depth: 1,
    discoveredAt: '2026-08-11T07:59:00Z',
    hostClassification: 'same_host',
    normalizedUrl: 'https://example.test/docs/private',
    runId: run.runId,
    updatedAt: '2026-08-11T08:00:00Z',
    ...overrides,
  }
}

function renderDetails(summary = run) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  })

  function Wrapper({ children }: Readonly<{ children: ReactNode }>) {
    return <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  }

  return render(<WebRunDetails run={summary} />, { wrapper: Wrapper })
}

describe('WebRunDetails', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    await i18n.changeLanguage('en')
    i18n.addResource('en', 'translation', 'documents.webRunDetailsTitle', 'Web run details')
    i18n.addResource('en', 'translation', 'documents.pageUrlUnavailable', 'Page URL unavailable')
    mocks.listPages.mockResolvedValue([page()])
  })

  it('gives the expanded details panel its own heading', async () => {
    renderDetails()

    expect(await screen.findByRole('heading', { name: 'Web run details' })).toBeInTheDocument()
  })

  it('does not expose internal classification detail to the operator', async () => {
    mocks.listPages.mockResolvedValue([
      page({ classificationDetail: 'crawl:blocklist:prefix:/private' }),
    ])
    renderDetails()

    expect(await screen.findByText('Excluded by URL filter')).toBeInTheDocument()
    expect(screen.queryByText('crawl:blocklist:prefix:/private')).not.toBeInTheDocument()
  })

  it('links only navigable pages and keeps the reason for an unavailable address', async () => {
    mocks.listPages.mockResolvedValue([
      page({ normalizedUrl: '' }),
      page({ candidateId: 'other', normalizedUrl: 'unavailable' }),
      page({ candidateId: 'link', finalUrl: 'https://example.test/guide' }),
    ])
    renderDetails()
    expect(await screen.findByText('Page URL unavailable')).toBeVisible()
    const link = screen.getByRole('link')
    expect(link).toHaveAttribute('href', 'https://example.test/guide')
    expect(link).toHaveAccessibleName('https://example.test/guide')
    expect(link).toHaveAttribute('rel', 'noopener noreferrer')
  })

  it('keeps the query and refreshes the pages when the run finishes', async () => {
    const user = userEvent.setup()
    const active = { ...run, runState: 'processing' as const }
    const view = renderDetails(active)
    await user.type(await screen.findByRole('searchbox'), 'guide')
    expect(screen.getByText('No matching pages')).toBeVisible()
    view.rerender(<WebRunDetails run={active} />)
    expect(mocks.listPages).toHaveBeenCalledOnce()
    mocks.listPages.mockResolvedValue([page({ normalizedUrl: 'https://example.test/guide' })])
    view.rerender(<WebRunDetails run={run} />)
    expect(await screen.findByRole('link', { name: /guide/ })).toBeVisible()
    expect(screen.getByRole('searchbox')).toHaveValue('guide')
    expect(mocks.listPages).toHaveBeenCalledTimes(2)
  })

  it('distinguishes a failed read from an empty list and retries only the page query', async () => {
    const user = userEvent.setup()
    mocks.listPages.mockRejectedValueOnce(new Error('upstream error'))
    renderDetails()
    expect(screen.getByRole('status')).toHaveTextContent('Loading pages')
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load pages')
    expect(screen.queryByText('No pages yet')).toBeNull()
    expect(screen.queryByText('upstream error')).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    expect(await screen.findByRole('link')).toBeVisible()
    expect(mocks.listPages).toHaveBeenCalledTimes(2)
  })

  it('shows no filters before the first page is discovered', async () => {
    mocks.listPages.mockResolvedValue([])
    renderDetails()
    expect(await screen.findByText('No pages yet')).toBeVisible()
    expect(screen.queryByRole('searchbox')).toBeNull()
    expect(screen.queryByRole('combobox')).toBeNull()
  })

  it('returns to the first page when filtering by visible reason or status', async () => {
    const user = userEvent.setup()
    const url = 'https://example.test/'
    mocks.listPages.mockResolvedValue([
      ...Array.from({ length: 100 }, (_, i) =>
        page({ candidateId: `page-${i}`, normalizedUrl: `${url}${i}` }),
      ),
      page({ candidateState: 'processed', classificationReason: 'seed_accepted' }),
    ])
    renderDetails()
    const search = await screen.findByRole('searchbox', { name: 'URL, type or reason' })
    const status = screen.getByRole('combobox', { name: 'Page status' })
    const next = screen.getByRole('button', { name: 'Next' })
    await user.click(next)
    expect(screen.queryByText(`${url}0`)).toBeNull()
    await user.type(search, 'excluded by url')
    expect(screen.getByText(`${url}0`)).toBeVisible()
    await chooseOption(user, status, 'Processed')
    expect(screen.getByText('No matching pages')).toBeVisible()
    await user.clear(search)
    expect(screen.getByText('https://example.test/docs/private')).toBeVisible()
    await chooseOption(user, status, 'All statuses')
    await user.click(screen.getByRole('button', { name: 'Next' }))
    await chooseOption(user, status, 'Excluded')
    expect(screen.getByText(`${url}0`)).toBeVisible()
  })
})
