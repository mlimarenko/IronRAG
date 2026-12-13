import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { WebIngestPolicy } from '@/shared/api/generated'
import { ApiError } from '@/shared/api/runtime'
import { catalogLibrary } from '@/shared/api/mocks/fixtures/catalog-library'
import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'
import type { Library } from '@/shared/types'
import { useWebIngestController } from './useWebIngestController'
import { WebIngestDialog } from './WebIngestDialog'

const mocks = vi.hoisted(() => ({
  createRun: vi.fn(),
  error: vi.fn(),
  load: vi.fn(),
  save: vi.fn(),
}))
vi.mock('sonner', () => ({ toast: { error: mocks.error, success: vi.fn() } }))
vi.mock('@/shared/api', () => ({
  adminApi: { updateWebIngestPolicy: mocks.save },
  documentsApi: { createWebIngestRun: mocks.createRun },
  queries: {
    getCatalogLibraryOptions: () => ({ queryKey: ['catalog-library'], queryFn: mocks.load }),
  },
}))

const library = catalogLibrary()
const policy: WebIngestPolicy = {
  crawlFilter: { allowPatterns: [{ kind: 'path_prefix', value: '/docs/' }], blockPatterns: [] },
  materializationFilter: { allowPatterns: [], blockPatterns: [] },
}

function Harness() {
  const controller = useWebIngestController({
    activeLibrary: { id: library.id } as Library,
    errorMessage: (_error, fallback) => fallback,
    loadFirstPage: async () => {},
    refreshWebRuns: async () => {},
    t: i18n.t,
    webRuns: [],
  })
  return (
    <>
      <button onClick={controller.openCreateDialog}>Open</button>
      {controller.addLinkOpen && <WebIngestDialog controller={controller} />}
    </>
  )
}

async function openDialog() {
  const user = userEvent.setup()
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  render(
    <QueryClientProvider client={client}>
      <Harness />
    </QueryClientProvider>,
  )
  expect(mocks.load).not.toHaveBeenCalled()
  await user.click(screen.getByText('Open'))
  return { user, start: () => screen.getByRole('button', { name: 'Start import' }) }
}

describe('WebIngestDialog', () => {
  beforeEach(async () => {
    vi.resetAllMocks()
    mocks.load.mockResolvedValue({ ...library, webIngestPolicy: policy })
    mocks.save.mockImplementation(async (_id, webIngestPolicy) => ({ ...library, webIngestPolicy }))
    await i18n.changeLanguage('en')
  })

  it('does not present a failed read as an empty policy and lets the user retry', async () => {
    mocks.load.mockRejectedValueOnce(new Error('offline'))
    const { user, start } = await openDialog()
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load library rules')
    expect(screen.queryByText('No additional restrictions')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Start import' })).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    expect(await screen.findByText('Crawl: allow 1, block 0.')).toBeVisible()
    expect(start()).toBeEnabled()
  })

  it('focuses the first error again after cancelling and drops the unsaved rules', async () => {
    const { user, start } = await openDialog()
    const seed = await screen.findByLabelText(/Page URL/)
    await user.click(start())
    expect(seed).toHaveFocus()
    expect(seed).toHaveAccessibleDescription(/Enter a page URL/)
    await user.type(seed, 'docs.example.org')
    const depth = screen.getByRole('spinbutton', { name: 'Max depth' })
    await user.clear(depth)
    await user.type(depth, '101')
    await user.click(start())
    expect(depth).toHaveFocus()
    expect(depth).toHaveAccessibleDescription(/from 0 to 100/)
    await user.click(screen.getByText('URL rules'))
    await user.clear(screen.getAllByLabelText('Allow URLs')[0]!)
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    await user.click(screen.getByText('Open'))
    expect(await screen.findByText('Crawl: allow 1, block 0.')).toBeVisible()
    await user.click(screen.getByRole('button', { name: 'Start import' }))
    expect(screen.getByLabelText(/Page URL/)).toHaveFocus()
    expect(mocks.createRun).not.toHaveBeenCalled()
    expect(mocks.save).not.toHaveBeenCalled()
  })

  it('does not start from cached rules if the next read fails', async () => {
    const { user } = await openDialog()
    await screen.findByLabelText(/Page URL/)
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    mocks.load.mockRejectedValueOnce(new Error('offline'))
    await user.click(screen.getByText('Open'))
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load library rules')
    expect(screen.queryByLabelText(/Page URL/)).toBeNull()
    expect(mocks.createRun).not.toHaveBeenCalled()
    expect(mocks.save).not.toHaveBeenCalled()
  })

  it('opens the rule containing the error and keeps the URL check separate from submission', async () => {
    const { user, start } = await openDialog()
    await user.type(await screen.findByLabelText(/Page URL/), 'docs.example.org')
    const rules = screen.getByText('URL rules')
    await user.click(rules)
    expect(screen.queryByText('Passes')).toBeNull()
    await user.type(screen.getByLabelText('URL check'), 'docs.example.org/docs/index{Enter}')
    expect(screen.getAllByText('Passes')).toHaveLength(2)
    expect(mocks.createRun).not.toHaveBeenCalled()
    const block = screen.getAllByLabelText('Exclude URLs')[1]!
    await user.type(block, 'path_prefix:docs')
    await user.click(rules)
    await user.click(start())
    expect(rules.closest('details')).toHaveAttribute('open')
    expect(block).toHaveFocus()
    expect(block).toHaveAccessibleDescription(/Line 1: start the path/)
    expect(mocks.save).not.toHaveBeenCalled()
    expect(mocks.createRun).not.toHaveBeenCalled()
  })

  it('never applies a hidden draft, even when saving document rules in single-page mode', async () => {
    const { user, start } = await openDialog()
    await user.type(await screen.findByLabelText(/Page URL/), 'docs.example.org')
    await user.click(screen.getByText('URL rules'))
    await user.type(screen.getAllByLabelText('Exclude URLs')[0]!, 'bad:rule')
    await chooseOption(user, screen.getByRole('combobox', { name: 'Mode' }), 'Single page')
    expect(screen.queryByRole('combobox', { name: 'Crawl boundary' })).toBeNull()
    expect(screen.queryByLabelText(/Max pages/)).toBeNull()
    expect(screen.queryByText(/Crawl: allow/)).toBeNull()
    await user.type(screen.getByLabelText('Exclude URLs'), '/drafts')
    await user.click(screen.getByText('URL rules'))
    expect(screen.getByText(/saves these rules to the library/)).toBeVisible()
    await user.click(start())
    const expected = {
      crawlFilter: policy.crawlFilter,
      materializationFilter: {
        allowPatterns: [],
        blockPatterns: [{ kind: 'path_prefix', value: '/drafts' }],
      },
    }
    await waitFor(() => expect(mocks.createRun).toHaveBeenCalledOnce())
    expect(mocks.save).toHaveBeenCalledWith(library.id, expected)
    expect(mocks.createRun).toHaveBeenCalledWith(
      expect.objectContaining({
        ...expected,
        mode: 'single_page',
        seedUrl: 'https://docs.example.org/',
        maxDepth: 0,
        maxPages: 1,
      }),
    )
  })

  it('keeps edits after a failed save and does not save twice if only the import failed', async () => {
    mocks.save.mockRejectedValueOnce(new Error('offline'))
    mocks.createRun.mockRejectedValueOnce(new ApiError(503, { detail: 'internal detail' }))
    const { user, start } = await openDialog()
    const seed = await screen.findByLabelText(/Page URL/)
    await user.type(seed, 'docs.example.org')
    await user.click(screen.getByText('URL rules'))
    const block = screen.getAllByLabelText('Exclude URLs')[1]!
    await user.type(block, '/drafts')
    await user.click(start())
    await waitFor(() =>
      expect(mocks.error).toHaveBeenCalledWith(
        'Could not save library rules. The import did not start. Try again.',
      ),
    )
    expect(mocks.createRun).not.toHaveBeenCalled()
    expect(seed).toHaveValue('docs.example.org')
    expect(block).toHaveValue('/drafts')
    await user.click(start())
    await waitFor(() =>
      expect(mocks.error).toHaveBeenLastCalledWith(
        'Library rules saved. Web import is temporarily unavailable. Try again later.',
      ),
    )
    expect(mocks.save).toHaveBeenCalledTimes(2)
    expect(block).toHaveValue('/drafts')
    await user.click(start())
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(mocks.save).toHaveBeenCalledTimes(2)
    expect(mocks.createRun).toHaveBeenCalledTimes(2)
  })

  it('starts the default run without writing unchanged settings', async () => {
    const { user, start } = await openDialog()
    await user.type(await screen.findByLabelText(/Page URL/), 'docs.example.org/docs/')
    await user.click(start())
    await waitFor(() => expect(mocks.createRun).toHaveBeenCalledOnce())
    expect(mocks.createRun).toHaveBeenCalledWith({
      ...policy,
      libraryId: library.id,
      mode: 'recursive_crawl',
      seedUrl: 'https://docs.example.org/docs/',
      maxDepth: 3,
      maxPages: 100,
      boundaryPolicy: 'same_host',
    })
    expect(mocks.save).not.toHaveBeenCalled()
  })
})
