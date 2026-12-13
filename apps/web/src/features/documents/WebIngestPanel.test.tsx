import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'

import type { WebIngestRunListItem } from '@/shared/api'

import type { WebIngestController } from './components/documents-page/useWebIngestController'
import { WebIngestPanel } from './WebIngestPanel'

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => ({ locale: 'en' }),
}))

vi.mock('./components/documents-page/WebIngestDialog', () => ({
  WebIngestDialog: () => null,
}))

vi.mock('./components/documents-page/WebRunDetails', () => ({
  WebRunDetails: () => null,
}))

const run: WebIngestRunListItem = {
  boundaryPolicy: 'same_host',
  counts: {
    blocked: 0,
    canceled: 0,
    discovered: 4,
    duplicates: 0,
    eligible: 4,
    excluded: 0,
    failed: 0,
    processed: 2,
    processing: 2,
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
  runState: 'processing',
  seedUrl: 'https://example.test/docs',
}

function controllerWithRuns(webRuns: WebIngestRunListItem[]): WebIngestController {
  return {
    openCreateDialog: vi.fn(),
    refreshWebRuns: vi.fn(),
    webRuns,
  } as unknown as WebIngestController
}

describe('WebIngestPanel', () => {
  const ready = { refreshing: false, failed: false }

  it('leaves link creation to the page header for an empty list', () => {
    render(<WebIngestPanel {...ready} controller={controllerWithRuns([])} canWrite />)
    expect(screen.getByText('No web imports yet')).toBeInTheDocument()
    expect(screen.queryByRole('button')).not.toBeInTheDocument()
  })

  it('distinguishes a pending read and a retryable failure from a successful empty list', async () => {
    const user = userEvent.setup()
    const controller = controllerWithRuns([])
    const { rerender } = render(
      <WebIngestPanel controller={controller} canWrite refreshing failed={false} />,
    )
    expect(screen.getByRole('status')).toBeVisible()
    expect(screen.queryByText('No web imports yet')).toBeNull()
    rerender(<WebIngestPanel controller={controller} canWrite refreshing={false} failed />)
    expect(screen.getByRole('alert')).toHaveTextContent('Could not load web imports')
    expect(screen.queryByText('No web imports yet')).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    expect(controller.refreshWebRuns).toHaveBeenCalledOnce()
  })

  it('exposes a single disclosure for the run, separate from the other actions', async () => {
    const user = userEvent.setup()
    render(<WebIngestPanel {...ready} controller={controllerWithRuns([run])} canWrite={false} />)
    const toggle = screen.getByRole('button', { name: /example.test/ })
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    await user.click(toggle)
    expect(toggle).toHaveAttribute('aria-expanded', 'true')
    await user.keyboard('{Enter}')
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('button', { name: 'Details' })).not.toBeInTheDocument()
  })

  it('groups the actions by start page and reserves cancellation for writers', async () => {
    const user = userEvent.setup()
    const controller = { ...controllerWithRuns([run]), cancelRun: vi.fn() }
    const { rerender } = render(
      <WebIngestPanel {...ready} controller={controller} canWrite={false} />,
    )
    const actions = within(screen.getByRole('group', { name: run.seedUrl }))
    const link = actions.getByRole('link', { name: 'Open start page' })
    expect(link).toHaveAttribute('href', run.seedUrl)
    expect(link).toHaveAttribute('rel', 'noopener noreferrer')
    expect(actions.getByRole('button', { name: 'Copy URL' })).toBeVisible()
    expect(actions.queryByRole('button', { name: 'Cancel run' })).toBeNull()
    rerender(<WebIngestPanel {...ready} controller={controller} canWrite />)
    await user.click(actions.getByRole('button', { name: 'Cancel run' }))
    expect(controller.cancelRun).toHaveBeenCalledWith(run.runId)
  })

  it('omits crawl limits and dead links for a single page without a usable address', async () => {
    const single = { ...run, mode: 'single_page', seedUrl: 'unavailable' }
    render(<WebIngestPanel {...ready} controller={controllerWithRuns([single])} canWrite={false} />)
    await userEvent.setup().click(screen.getByRole('button', { name: /unavailable/ }))
    expect(screen.queryByRole('link')).toBeNull()
    expect(screen.queryByText(/Max depth/)).toBeNull()
  })
})
