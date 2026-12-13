import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryRouter, RouterProvider } from 'react-router-dom'
import { toast } from 'sonner'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'
import { queries } from '@/shared/api'
import { chooseOption } from '@/shared/test/chooseOption'
import type {
  CatalogLibraryResponse,
  DeliveryAttemptResponse,
  SubscriptionResponse,
} from '@/shared/api/generated'
import WebhooksAdmin from './WebhooksAdmin'

const workspace = { id: 'workspace-1', name: 'Workspace One' }

const hookLibrary = {
  displayName: 'Library One',
  id: 'library-1',
  slug: 'library-one',
  workspaceId: workspace.id,
} as CatalogLibraryResponse

const activeHook: SubscriptionResponse = {
  active: true,
  deletionPending: false,
  createdAt: '2026-08-01T00:00:00Z',
  displayName: 'Ready notifier',
  eventTypes: ['revision.ready'],
  id: 'hook-active',
  targetUrl: 'https://hooks.example/ready',
  updatedAt: '2026-08-01T00:00:00Z',
  workspaceId: workspace.id,
}

const pausedHook: SubscriptionResponse = {
  active: false,
  deletionPending: false,
  createdAt: '2026-08-02T00:00:00Z',
  displayName: 'Delete notifier',
  eventTypes: ['document.deleted'],
  id: 'hook-paused',
  libraryId: hookLibrary.id,
  targetUrl: 'https://hooks.example/delete',
  updatedAt: '2026-08-02T00:00:00Z',
  workspaceId: workspace.id,
}

const delivery: DeliveryAttemptResponse = {
  attemptNumber: 2,
  createdAt: '2026-08-03T00:00:00Z',
  deliveryState: 'failed',
  errorMessage: 'connection reset',
  eventId: 'event-1',
  eventType: 'revision.ready',
  id: 'delivery-1',
  nextAttemptAt: '2026-08-03T01:00:00Z',
  responseStatus: 500,
  subscriptionId: activeHook.id,
  targetUrl: activeHook.targetUrl,
}

const secret = 's'.repeat(32)

const mocks = vi.hoisted(() => {
  const state: {
    appLibraries: Array<{ id: string; name: string }>
    appWorkspace: { id: string; name: string } | null
    catalogLibraries: CatalogLibraryResponse[]
    deliveries: DeliveryAttemptResponse[]
    deliveriesState: 'loading' | 'error' | 'ready' | 'empty'
    detail: SubscriptionResponse | null
    detailState: 'loading' | 'error' | 'ready'
    librariesTotal: number
    subscriptions: SubscriptionResponse[]
    subscriptionsState: 'loading' | 'error' | 'ready'
  } = {
    appLibraries: [],
    appWorkspace: {
      id: 'workspace-1',
      name: 'Workspace One',
    },
    catalogLibraries: [],
    deliveries: [],
    deliveriesState: 'ready',
    detail: null,
    detailState: 'ready',
    librariesTotal: 1,
    subscriptions: [],
    subscriptionsState: 'ready',
  }
  return {
    ...state,
    listLibraries: vi.fn(),
    listWebhooks: vi.fn(),
    createWebhook: vi.fn(),
    deleteWebhook: vi.fn(),
    updateWebhook: vi.fn(),
  }
})

vi.mock('sonner', () => ({
  toast: {
    dismiss: vi.fn(),
    error: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
  },
}))

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => ({
    activeWorkspace: mocks.appWorkspace,
    libraries: mocks.appLibraries,
    locale: 'en',
  }),
}))

vi.mock('@/shared/api/generated', () => ({
  Webhooks: {
    listWebhookSubscriptions: mocks.listWebhooks,
    createWebhookSubscription: mocks.createWebhook,
    deleteWebhookSubscription: mocks.deleteWebhook,
    updateWebhookSubscription: mocks.updateWebhook,
  },
}))

vi.mock('@/shared/api', async () => ({
  ...(await import('@/shared/api/runtime')),
  Catalog: {
    listCatalogLibraries: async ({ query }: { query: { offset: number } }) => ({
      data: await mocks.listLibraries(query.offset),
    }),
  },
  queries: {
    listCatalogLibrariesQueryKey: ({ path }: { path: { workspaceId: string } }) => [
      { _id: 'listCatalogLibraries', path },
    ],
    listWebhookSubscriptionsQueryKey: ({ path }: { path: { workspaceId: string } }) => [
      'admin',
      'webhook-subscriptions',
      path.workspaceId,
    ],
    listWebhookDeliveryAttemptsQueryKey: () => ['admin', 'webhook-deliveries'],
    getWebhookSubscriptionQueryKey: ({ path }: { path: { subscriptionId: string } }) => [
      'admin',
      'webhook-detail',
      path.subscriptionId,
    ],
    getWebhookSubscriptionOptions: ({ path }: { path: { subscriptionId: string } }) => ({
      queryFn: async () => {
        if (mocks.detailState === 'loading') return await new Promise(() => undefined)
        if (mocks.detailState === 'error') throw new Error('detail failed')
        return mocks.detail ?? mocks.subscriptions.find((hook) => hook.id === path.subscriptionId)
      },
      queryKey: ['admin', 'webhook-detail', path.subscriptionId],
    }),
    listWebhookDeliveryAttemptsOptions: ({ query }: { query: { state?: string } }) => ({
      queryFn: async () => {
        if (mocks.deliveriesState === 'loading') return await new Promise(() => undefined)
        if (mocks.deliveriesState === 'error') throw new Error('deliveries failed')
        return { items: mocks.deliveriesState === 'empty' ? [] : mocks.deliveries }
      },
      queryKey: ['admin', 'webhook-deliveries', query],
    }),
  },
}))

function renderWebhooks(
  queryClient = new QueryClient({
    defaultOptions: { mutations: { retry: false }, queries: { retry: false } },
  }),
) {
  const router = createMemoryRouter([{ element: <WebhooksAdmin />, path: '/admin/webhooks' }], {
    initialEntries: ['/admin/webhooks'],
  })
  const { unmount } = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  )
  return { queryClient, unmount }
}

async function openCreateForm(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByRole('button', { name: 'Create webhook' }))
  return screen.findByRole('dialog', { name: 'Create webhook' })
}

async function fillCreateForm(
  user: ReturnType<typeof userEvent.setup>,
  dialog: HTMLElement,
  name = 'New hook',
) {
  await user.click(within(dialog).getByRole('textbox', { name: 'Name' }))
  await user.paste(name)
  await user.click(within(dialog).getByRole('textbox', { name: 'Target URL' }))
  await user.paste('https://hooks.example/new')
  await user.click(within(dialog).getByRole('checkbox', { name: 'Revision ready' }))
  await user.click(within(dialog).getByLabelText(/^Signing secret/))
  await user.paste(secret)
}

describe('WebhooksAdmin', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    mocks.appLibraries = [{ id: hookLibrary.id, name: hookLibrary.displayName }]
    mocks.appWorkspace = { ...workspace }
    mocks.subscriptions = [activeHook, pausedHook]
    mocks.subscriptionsState = 'ready'
    mocks.detail = activeHook
    mocks.detailState = 'ready'
    mocks.deliveries = [delivery]
    mocks.deliveriesState = 'ready'
    mocks.catalogLibraries = [hookLibrary]
    mocks.librariesTotal = 1
    mocks.listLibraries.mockReset().mockImplementation(async (offset = 0) => ({
      items: mocks.catalogLibraries.slice(offset, offset + 100),
      limit: 100,
      offset,
      totalCount: mocks.librariesTotal,
    }))
    mocks.listWebhooks.mockReset().mockImplementation(async () => {
      if (mocks.subscriptionsState === 'loading') return await new Promise(() => undefined)
      if (mocks.subscriptionsState === 'error') throw new Error('webhooks failed')
      return { data: { items: mocks.subscriptions } }
    })
    mocks.createWebhook.mockResolvedValue({ data: activeHook })
    mocks.updateWebhook.mockResolvedValue({ data: activeHook })
    mocks.deleteWebhook.mockReset().mockResolvedValue({ response: { status: 204 } })
    await i18n.changeLanguage('en')
  })

  it('requires an active workspace', () => {
    mocks.appWorkspace = null
    renderWebhooks()

    expect(screen.getByText('Select an active workspace to manage webhooks.')).toBeInTheDocument()
  })

  it('shows the loading state', async () => {
    mocks.subscriptionsState = 'loading'
    renderWebhooks()

    expect(await screen.findByText('Loading')).toBeInTheDocument()
  })

  it('shows a load error', async () => {
    mocks.subscriptionsState = 'error'
    renderWebhooks()

    expect(await screen.findByText('Could not load webhooks.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument()
  })

  it('shows the empty workspace state', async () => {
    mocks.subscriptions = []
    renderWebhooks()

    expect(await screen.findByText('No webhooks yet')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: /Create/ })).toHaveLength(1)
    expect(screen.queryByRole('combobox')).not.toBeInTheDocument()
    const user = userEvent.setup()
    const dialog = await openCreateForm(user)
    expect(dialog.querySelector('[aria-invalid=true]')).toBeNull()
    const name = within(dialog).getByRole('textbox', { name: 'Name' })
    await user.click(name)
    await user.tab()
    expect(name).toBeInvalid()
    expect(name).toHaveAccessibleDescription(/Enter a name/)
    expect(dialog.querySelectorAll('[aria-invalid=true]')).toHaveLength(1)
    await user.type(name, 'Documents')
    expect(name).toBeValid()
  })

  it('lists webhook addresses, events and scope names in one grid', async () => {
    renderWebhooks()

    expect(await screen.findByText(activeHook.displayName)).toBeInTheDocument()
    expect(screen.getByText(pausedHook.displayName)).toBeInTheDocument()
    expect(screen.getByRole('table', { name: 'Webhooks' })).toBeVisible()
    expect(screen.getByRole('link', { name: activeHook.targetUrl })).toHaveAttribute(
      'href',
      activeHook.targetUrl,
    )
    expect(screen.getByText('Revision ready')).toBeInTheDocument()
    expect(screen.getByText('Workspace One')).toBeInTheDocument()
    expect(screen.getByText(hookLibrary.displayName)).toBeInTheDocument()
  })

  it('does not read the catalog when the shell sample already names the scoped libraries', async () => {
    renderWebhooks()

    expect(await screen.findByText(hookLibrary.displayName)).toBeInTheDocument()
    expect(mocks.listLibraries).not.toHaveBeenCalled()
  })

  it('does not disambiguate subscriptions sharing a scope or fetch the catalog', async () => {
    mocks.subscriptions = [
      activeHook,
      { ...activeHook, id: 'workspace-second', displayName: 'Second workspace hook' },
      pausedHook,
      { ...pausedHook, id: 'library-second', displayName: 'Second library hook' },
    ]
    renderWebhooks()

    expect(await screen.findByText('Second library hook')).toBeInTheDocument()
    expect(screen.getAllByText('Workspace One')).toHaveLength(2)
    expect(screen.getAllByText(hookLibrary.displayName)).toHaveLength(2)
    expect(screen.queryByText(/Workspace One ·/)).toBeNull()
    expect(screen.queryByText(/Library One ·/)).toBeNull()
    expect(mocks.listLibraries).not.toHaveBeenCalled()
  })

  it('names and filters scoped libraries outside the shell sample by their identifier', async () => {
    const user = userEvent.setup()
    const libraryTwo = { ...hookLibrary, id: 'library-two', displayName: 'Library Two' }
    const libraryNine = { ...hookLibrary, id: 'library-nine', displayName: 'Library Nine' }
    mocks.catalogLibraries = [hookLibrary, libraryTwo, libraryNine]
    mocks.librariesTotal = 3
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-two', displayName: 'Hook two', libraryId: libraryTwo.id },
      { ...pausedHook, id: 'hook-nine', displayName: 'Hook nine', libraryId: libraryNine.id },
    ]
    renderWebhooks()

    expect(await screen.findByText(libraryTwo.displayName)).toBeInTheDocument()
    expect(screen.getByText(libraryNine.displayName)).toBeInTheDocument()
    expect(mocks.listLibraries).toHaveBeenCalledTimes(1)
    await user.click(screen.getByRole('button', { name: /Values in Scope/ }))
    const filter = screen.getByRole('dialog', { name: 'Scope' })
    expect(within(filter).getByRole('checkbox', { name: /^Library Two/ })).toBeInTheDocument()
    expect(within(filter).getByRole('checkbox', { name: /^Library Nine/ })).toBeInTheDocument()
    await user.click(within(filter).getByRole('checkbox', { name: /^Library Nine/ }))
    await user.keyboard('{Escape}')

    expect(screen.getByText('Hook nine')).toBeInTheDocument()
    expect(screen.queryByText('Hook two')).toBeNull()
  })

  it('separates libraries with the same name by their allowed slug', async () => {
    const user = userEvent.setup()
    const first = { ...hookLibrary, id: 'library-a', displayName: 'Shared', slug: 'shared-a' }
    const second = { ...hookLibrary, id: 'library-b', displayName: 'Shared', slug: 'shared-b' }
    mocks.appLibraries = [
      { id: first.id, name: first.displayName },
      { id: second.id, name: second.displayName },
    ]
    mocks.catalogLibraries = [first, second]
    mocks.librariesTotal = 2
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-a', displayName: 'Hook A', libraryId: first.id },
      { ...pausedHook, id: 'hook-b', displayName: 'Hook B', libraryId: second.id },
    ]
    renderWebhooks()

    expect(await screen.findByText('Hook A')).toBeInTheDocument()
    expect(await screen.findByText('Shared · shared-a')).toBeInTheDocument()
    expect(screen.getByText('Shared · shared-b')).toBeInTheDocument()
    expect(mocks.listLibraries).toHaveBeenCalledTimes(1)
    await user.click(screen.getByRole('button', { name: /Values in Scope/ }))
    const filter = screen.getByRole('dialog', { name: 'Scope' })
    expect(within(filter).getByRole('checkbox', { name: /^Shared · shared-a/ })).toBeInTheDocument()
    await user.click(within(filter).getByRole('checkbox', { name: /^Shared · shared-b/ }))
    await user.keyboard('{Escape}')

    expect(screen.getByText('Hook B')).toBeInTheDocument()
    expect(screen.queryByText('Hook A')).toBeNull()
  })

  it('keeps an unnamed duplicate distinguishable beyond the first catalog page', async () => {
    const user = userEvent.setup()
    mocks.appLibraries = [
      { id: 'library-a', name: 'Shared' },
      { id: 'library-b', name: 'Shared' },
    ]
    mocks.catalogLibraries = []
    mocks.librariesTotal = 250
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-a', displayName: 'Hook A', libraryId: 'library-a' },
      { ...pausedHook, id: 'hook-b', displayName: 'Hook B', libraryId: 'library-b' },
    ]
    renderWebhooks()

    expect(await screen.findByText('Hook A')).toBeInTheDocument()
    expect(await screen.findByText('Shared · library-a')).toBeInTheDocument()
    expect(screen.getByText('Shared · library-b')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: /Values in Scope/ }))
    const filter = screen.getByRole('dialog', { name: 'Scope' })
    expect(
      within(filter).getByRole('checkbox', { name: /^Shared · library-a/ }),
    ).toBeInTheDocument()
    await user.click(within(filter).getByRole('checkbox', { name: /^Shared · library-b/ }))
    await user.keyboard('{Escape}')

    expect(screen.getByText('Hook B')).toBeInTheDocument()
    expect(screen.queryByText('Hook A')).toBeNull()
  })

  it('searches addresses beyond the first cursor page and distinguishes no matches', async () => {
    const user = userEvent.setup()
    mocks.listWebhooks
      .mockResolvedValueOnce({ data: { items: [activeHook], nextCursor: 'next' } })
      .mockResolvedValueOnce({ data: { items: [pausedHook] } })
    renderWebhooks()
    await screen.findByText(activeHook.displayName)
    expect(mocks.listWebhooks).toHaveBeenLastCalledWith(
      expect.objectContaining({
        query: { cursor: 'next', limit: 200 },
      }),
    )
    const search = screen.getByRole('searchbox', { name: 'Search webhooks' })
    await user.type(search, 'example/delete')

    expect(screen.getByText(pausedHook.displayName)).toBeInTheDocument()
    expect(screen.queryByText(activeHook.displayName)).not.toBeInTheDocument()
    await user.type(search, '/missing')
    expect(screen.getByText('No matching webhooks')).toBeVisible()
    await user.clear(search)
    expect(screen.getByText(activeHook.displayName)).toBeVisible()
    expect(mocks.listWebhooks).toHaveBeenCalledTimes(2)
  })

  it('never presents a partial workspace when a cursor page fails', async () => {
    const user = userEvent.setup()
    mocks.listWebhooks
      .mockResolvedValueOnce({ data: { items: [activeHook], nextCursor: 'next' } })
      .mockRejectedValueOnce(new Error('interrupted'))
    renderWebhooks()
    await screen.findByText('Could not load webhooks.')
    expect(screen.queryByText(activeHook.displayName)).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    expect(await screen.findByText(pausedHook.displayName)).toBeVisible()
  })

  it.each([
    { items: [{ ...activeHook, workspaceId: 'other' }] },
    { items: [{ ...activeHook, deletionPending: undefined }] },
    { items: [{ ...activeHook, deletionPending: true }] },
    { items: [{ ...activeHook, targetUrl: 'ftp://example.test/other' }] },
    { items: [activeHook, activeHook] },
    { items: [], nextCursor: 'missing' },
    { items: [activeHook], nextCursor: '' },
  ])('rejects inconsistent subscription pages before showing actions: %#', async (data) => {
    mocks.listWebhooks.mockResolvedValueOnce({ data })
    renderWebhooks()
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load webhooks.')
    expect(screen.queryByRole('button', { name: /Edit ·/ })).toBeNull()
    expect(mocks.listWebhooks).toHaveBeenCalledTimes(1)
  })

  it('does not expose cached rows or a partial page after a failed refresh', async () => {
    const { queryClient } = renderWebhooks()
    await screen.findByText(activeHook.displayName)
    mocks.listWebhooks
      .mockResolvedValueOnce({ data: { items: [activeHook], nextCursor: 'next' } })
      .mockResolvedValueOnce({ data: { items: [pausedHook], nextCursor: 'next' } })
    await act(() => queryClient.invalidateQueries())
    await screen.findByText('Could not load webhooks.')
    expect(screen.queryByText(activeHook.displayName)).toBeNull()
    expect(screen.queryByText(pausedHook.displayName)).toBeNull()
    expect(mocks.listWebhooks).toHaveBeenCalledTimes(3)
  })

  it('filters the list by paused status', async () => {
    const user = userEvent.setup()
    renderWebhooks()
    await screen.findByText(activeHook.displayName)

    await user.click(screen.getByRole('button', { name: /Values in Status/ }))
    await user.click(screen.getByRole('checkbox', { name: /^Paused/ }))
    await user.keyboard('{Escape}')

    expect(screen.getByText(pausedHook.displayName)).toBeInTheDocument()
    expect(screen.queryByText(activeHook.displayName)).not.toBeInTheDocument()
  })

  it('keeps Save disabled until the create form is valid', async () => {
    const user = userEvent.setup()
    renderWebhooks()
    const dialog = await openCreateForm(user)

    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'x')
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    expect(mocks.createWebhook).not.toHaveBeenCalled()
  })

  it('creates a workspace-scoped webhook', async () => {
    const user = userEvent.setup()
    renderWebhooks()
    const dialog = await openCreateForm(user)
    await fillCreateForm(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(mocks.createWebhook).toHaveBeenCalledWith({
      body: {
        displayName: 'New hook',
        eventTypes: ['revision.ready'],
        secret,
        targetUrl: 'https://hooks.example/new',
      },
      path: { workspaceId: workspace.id },
    })
    expect(toast.success).toHaveBeenCalledWith('Webhook created.')
    await waitFor(() => {
      expect(dialog).not.toBeInTheDocument()
    })
  })

  it('creates a library-scoped webhook with custom headers', async () => {
    const user = userEvent.setup()
    renderWebhooks()
    const dialog = await openCreateForm(user)
    await fillCreateForm(user, dialog, 'Library hook')
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')
    await chooseOption(
      user,
      within(dialog).getByRole('combobox', { name: 'Library' }),
      hookLibrary.displayName,
    )
    await user.click(within(dialog).getByRole('button', { name: 'Add header' }))
    expect(within(dialog).getByLabelText('Header name')).toHaveFocus()
    await user.paste('X-Source')
    await user.click(within(dialog).getByLabelText('Header value'))
    await user.paste('ironrag')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(mocks.createWebhook).toHaveBeenCalledWith({
      body: {
        customHeaders: { 'X-Source': 'ironrag' },
        displayName: 'Library hook',
        eventTypes: ['revision.ready'],
        libraryId: hookLibrary.id,
        secret,
        targetUrl: 'https://hooks.example/new',
      },
      path: { workspaceId: workspace.id },
    })
  })

  it('reads a library that is absent from the shell and the first catalog page', async () => {
    const user = userEvent.setup()
    const farLibrary = {
      ...hookLibrary,
      id: 'library-far',
      displayName: 'Far Library',
      slug: 'far-library',
    }
    mocks.appLibraries = [{ id: 'library-near', name: 'Near Library' }]
    mocks.catalogLibraries = [
      ...Array.from({ length: 100 }, (_, index) => ({
        ...hookLibrary,
        id: `library-${index}`,
        displayName: `Filler ${index}`,
        slug: `filler-${index}`,
      })),
      farLibrary,
    ]
    mocks.librariesTotal = 101
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-far', displayName: 'Far hook', libraryId: farLibrary.id },
    ]
    renderWebhooks()

    expect(await screen.findByText('Far Library')).toBeInTheDocument()
    expect(mocks.listLibraries.mock.calls.map(([offset]) => offset)).toEqual([0, 100])
    await user.click(screen.getByRole('button', { name: /Values in Scope/ }))
    const filter = screen.getByRole('dialog', { name: 'Scope' })
    expect(within(filter).getByRole('checkbox', { name: /^Far Library/ })).toBeInTheDocument()
  })

  it('keeps an unavailable library distinguishable by its subscription id', async () => {
    const user = userEvent.setup()
    mocks.appLibraries = []
    mocks.catalogLibraries = []
    mocks.librariesTotal = 0
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-ghost', displayName: 'Ghost hook', libraryId: 'library-ghost' },
    ]
    renderWebhooks()

    expect(await screen.findByText('Ghost hook')).toBeInTheDocument()
    expect(screen.getByText('Library · library-ghost')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: /Values in Scope/ }))
    const filter = screen.getByRole('dialog', { name: 'Scope' })
    expect(
      within(filter).getByRole('checkbox', { name: /^Library · library-ghost/ }),
    ).toBeInTheDocument()
  })

  it('creates a webhook with the chosen one of two identically named libraries', async () => {
    const user = userEvent.setup()
    const first = { ...hookLibrary, id: 'library-a', displayName: 'Shared', slug: 'shared-a' }
    const second = { ...hookLibrary, id: 'library-b', displayName: 'Shared', slug: 'shared-b' }
    mocks.catalogLibraries = [first, second]
    mocks.librariesTotal = 2
    mocks.appLibraries = []
    renderWebhooks()
    const dialog = await openCreateForm(user)
    await fillCreateForm(user, dialog, 'Shared hook')
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')
    await chooseOption(
      user,
      within(dialog).getByRole('combobox', { name: 'Library' }),
      'Shared · shared-b',
    )
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(mocks.createWebhook).toHaveBeenCalledWith({
      body: expect.objectContaining({ displayName: 'Shared hook', libraryId: second.id }),
      path: { workspaceId: workspace.id },
    })
  })

  it('stops after a failed next catalog page and blocks creation', async () => {
    const user = userEvent.setup()
    const fillers = Array.from({ length: 100 }, (_, index) => ({
      ...hookLibrary,
      id: `library-${index}`,
      displayName: `Filler ${index}`,
      slug: `filler-${index}`,
    }))
    mocks.appLibraries = []
    mocks.catalogLibraries = fillers
    mocks.librariesTotal = 200
    mocks.listLibraries
      .mockReset()
      .mockResolvedValueOnce({ items: fillers, limit: 100, offset: 0, totalCount: 200 })
      .mockRejectedValue(new Error('page failed'))
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-late', displayName: 'Late hook', libraryId: 'library-late' },
    ]
    renderWebhooks()
    const dialog = await openCreateForm(user)
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')

    expect(await within(dialog).findByText('Failed to load libraries')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    await waitFor(() => expect(mocks.listLibraries).toHaveBeenCalledTimes(3))
    await new Promise((resolve) => setTimeout(resolve, 100))
    expect(mocks.listLibraries).toHaveBeenCalledTimes(3)
    expect(mocks.createWebhook).not.toHaveBeenCalled()
  })

  it('re-reads a catalog whose shifted page repeats an id', async () => {
    const user = userEvent.setup()
    const libraries = Array.from({ length: 101 }, (_, index) => ({
      ...hookLibrary,
      id: `library-${index}`,
      displayName: `Library ${index}`,
      slug: `library-${index}`,
    }))
    const moved = libraries[100]!
    mocks.appLibraries = []
    mocks.catalogLibraries = libraries
    mocks.librariesTotal = 101
    const responses = [
      { items: [moved, ...libraries.slice(0, 99)], limit: 100, offset: 0, totalCount: 101 },
      { items: [libraries[98]!], limit: 100, offset: 100, totalCount: 101 },
      { items: libraries.slice(0, 100), limit: 100, offset: 0, totalCount: 101 },
      { items: [libraries[100]!], limit: 100, offset: 100, totalCount: 101 },
    ]
    mocks.listLibraries.mockReset().mockImplementation(async () => responses.shift())
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-moved', displayName: 'Moved hook', libraryId: moved.id },
    ]
    renderWebhooks()

    expect(await screen.findByText(moved.displayName)).toBeInTheDocument()
    await waitFor(() =>
      expect(mocks.listLibraries.mock.calls.map(([offset]) => offset)).toEqual([0, 100, 0, 100]),
    )
    await user.click(screen.getByRole('button', { name: /Values in Scope/ }))
    const filter = screen.getByRole('dialog', { name: 'Scope' })
    expect(within(filter).getByRole('checkbox', { name: /^Library 100/ })).toBeInTheDocument()
  })

  it('refuses a catalog that keeps repeating an id after the re-read', async () => {
    const user = userEvent.setup()
    const libraries = Array.from({ length: 101 }, (_, index) => ({
      ...hookLibrary,
      id: `library-${index}`,
      displayName: `Library ${index}`,
      slug: `library-${index}`,
    }))
    mocks.appLibraries = []
    mocks.catalogLibraries = libraries
    mocks.librariesTotal = 101
    mocks.listLibraries.mockReset().mockImplementation(async (offset = 0) =>
      offset === 0
        ? {
            items: [libraries[100]!, ...libraries.slice(0, 99)],
            limit: 100,
            offset: 0,
            totalCount: 101,
          }
        : { items: [libraries[98]!], limit: 100, offset, totalCount: 101 },
    )
    mocks.subscriptions = [
      {
        ...pausedHook,
        id: 'hook-repeat',
        displayName: 'Repeat hook',
        libraryId: libraries[100]!.id,
      },
    ]
    renderWebhooks()
    const dialog = await openCreateForm(user)
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')

    expect(await within(dialog).findByText('Failed to load libraries')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    await waitFor(() => expect(mocks.listLibraries.mock.calls.length).toBeGreaterThanOrEqual(4))
    const bounded = mocks.listLibraries.mock.calls.length
    await new Promise((resolve) => setTimeout(resolve, 100))
    expect(mocks.listLibraries).toHaveBeenCalledTimes(bounded)
    expect(bounded).toBeLessThanOrEqual(8)
    expect(mocks.createWebhook).not.toHaveBeenCalled()
  })

  it('stops when a page answers a different offset', async () => {
    const user = userEvent.setup()
    const fillers = Array.from({ length: 100 }, (_, index) => ({
      ...hookLibrary,
      id: `library-${index}`,
      displayName: `Filler ${index}`,
      slug: `filler-${index}`,
    }))
    mocks.appLibraries = []
    mocks.catalogLibraries = fillers
    mocks.librariesTotal = 200
    // The second request asks for offset 100, but the answer claims offset 0.
    mocks.listLibraries.mockReset()
    mocks.listLibraries
      .mockResolvedValueOnce({ items: fillers, limit: 100, offset: 0, totalCount: 200 })
      .mockResolvedValueOnce({ items: fillers, limit: 100, offset: 0, totalCount: 200 })
      .mockResolvedValue({ items: fillers, limit: 100, offset: 0, totalCount: 200 })
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-offset', displayName: 'Offset hook', libraryId: 'library-late' },
    ]
    renderWebhooks()
    await waitFor(() => expect(mocks.listLibraries).toHaveBeenCalledTimes(2))
    await new Promise((resolve) => setTimeout(resolve, 100))
    expect(mocks.listLibraries).toHaveBeenCalledTimes(2)
    const dialog = await openCreateForm(user)
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')

    expect(await within(dialog).findByText('Failed to load libraries')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    const bounded = mocks.listLibraries.mock.calls.length
    await new Promise((resolve) => setTimeout(resolve, 100))
    expect(mocks.listLibraries.mock.calls.length).toBe(bounded)
    expect(bounded).toBeGreaterThanOrEqual(2)
    expect(bounded).toBeLessThanOrEqual(4)
    expect(mocks.createWebhook).not.toHaveBeenCalled()
  })

  it('refuses a page with more rows than its total count', async () => {
    const user = userEvent.setup()
    const first = { ...hookLibrary, id: 'row-a', displayName: 'Row A', slug: 'row-a' }
    const second = { ...hookLibrary, id: 'row-b', displayName: 'Row B', slug: 'row-b' }
    mocks.appLibraries = []
    mocks.catalogLibraries = [first, second]
    mocks.librariesTotal = 1
    mocks.listLibraries
      .mockReset()
      .mockResolvedValue({ items: [first, second], limit: 100, offset: 0, totalCount: 1 })
    mocks.subscriptions = [
      { ...pausedHook, id: 'hook-excess', displayName: 'Excess hook', libraryId: first.id },
    ]
    renderWebhooks()
    await waitFor(() => expect(mocks.listLibraries).toHaveBeenCalledTimes(1))
    await new Promise((resolve) => setTimeout(resolve, 100))
    expect(mocks.listLibraries).toHaveBeenCalledTimes(1)
    const dialog = await openCreateForm(user)
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')

    expect(await within(dialog).findByText('Failed to load libraries')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    expect(mocks.listLibraries.mock.calls.length).toBeLessThanOrEqual(2)
    expect(mocks.createWebhook).not.toHaveBeenCalled()
  })

  it('offers no library option while the next page is pending', async () => {
    const user = userEvent.setup()
    const first = { ...hookLibrary, id: 'shared-a', displayName: 'Shared', slug: 'shared-a' }
    const second = { ...hookLibrary, id: 'shared-b', displayName: 'Shared', slug: 'shared-b' }
    let resolvePage: ((value: unknown) => void) | undefined
    let requested = false
    mocks.catalogLibraries = [first, second]
    mocks.librariesTotal = 2
    mocks.listLibraries.mockReset().mockImplementation(async (_offset = 0) => {
      if (_offset === 0) {
        return { items: [first], limit: 100, offset: 0, totalCount: 2 }
      }
      requested = true
      return await new Promise((resolve) => {
        resolvePage = resolve
      })
    })
    renderWebhooks()
    const dialog = await openCreateForm(user)
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')

    await waitFor(() => expect(requested).toBe(true))
    expect(within(dialog).queryByRole('combobox', { name: 'Library' })).toBeNull()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    resolvePage?.({ items: [second], limit: 100, offset: 1, totalCount: 2 })

    const library = await within(dialog).findByRole('combobox', { name: 'Library' })
    await chooseOption(user, library, 'Shared · shared-b')
    expect(library).toHaveTextContent('Shared · shared-b')
  })

  it('blocks a stale single webhook library while its cached catalog refreshes', async () => {
    const user = userEvent.setup()
    const first = { ...hookLibrary, id: 'shared-a', displayName: 'Shared', slug: 'shared-a' }
    const second = { ...hookLibrary, id: 'shared-b', displayName: 'Shared', slug: 'shared-b' }
    let resolveRefresh: ((value: unknown) => void) | undefined
    const { queryClient } = renderWebhooks()
    act(() => {
      queryClient.setQueryData(
        [
          ...queries.listCatalogLibrariesQueryKey({ path: { workspaceId: workspace.id } }),
          'complete',
        ],
        [first],
      )
    })
    mocks.listLibraries.mockReset().mockImplementation(async (offset = 0) => {
      if (offset === 0) {
        return await new Promise((resolve) => {
          resolveRefresh = resolve
        })
      }
      return { items: [second], limit: 100, offset, totalCount: 2 }
    })
    const dialog = await openCreateForm(user)
    await fillCreateForm(user, dialog, 'Shared hook')
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Library' }), 'Shared')

    const callsBefore = mocks.listLibraries.mock.calls.length
    void queryClient.invalidateQueries({
      queryKey: queries.listCatalogLibrariesQueryKey({ path: { workspaceId: workspace.id } }),
    })
    await waitFor(() => expect(mocks.listLibraries.mock.calls.length).toBe(callsBefore + 1))
    expect(within(dialog).queryByRole('combobox', { name: 'Library' })).toBeNull()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    resolveRefresh?.({ items: [first], limit: 100, offset: 0, totalCount: 2 })

    const library = await within(dialog).findByRole('combobox', { name: 'Library' })
    await chooseOption(user, library, 'Shared · shared-b')
    expect(library).toHaveTextContent('Shared · shared-b')
    expect(mocks.createWebhook).not.toHaveBeenCalled()
  })

  it('blocks creation when the catalog mixes another workspace', async () => {
    const user = userEvent.setup()
    mocks.appLibraries = []
    mocks.catalogLibraries = [{ ...hookLibrary, workspaceId: 'workspace-other' }]
    mocks.librariesTotal = 1
    renderWebhooks()
    const dialog = await openCreateForm(user)
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')

    expect(await within(dialog).findByText('Failed to load libraries')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    expect(mocks.createWebhook).not.toHaveBeenCalled()
  })

  it('blocks submission if the selected library disappears from the catalog', async () => {
    const user = userEvent.setup()
    const { queryClient } = renderWebhooks()
    const dialog = await openCreateForm(user)
    await fillCreateForm(user, dialog)
    await chooseOption(user, within(dialog).getByRole('combobox', { name: 'Scope' }), 'Library')
    await chooseOption(
      user,
      within(dialog).getByRole('combobox', { name: 'Library' }),
      hookLibrary.displayName,
    )
    const save = within(dialog).getByRole('button', { name: 'Save' })
    expect(save).toBeEnabled()
    act(() => {
      queryClient.setQueryData(
        [
          ...queries.listCatalogLibrariesQueryKey({ path: { workspaceId: workspace.id } }),
          'complete',
        ],
        [],
      )
    })
    expect(await within(dialog).findByText(/no longer available/)).toBeVisible()
    expect(save).toBeDisabled()
    await user.click(save)
    expect(mocks.createWebhook).not.toHaveBeenCalled()
  })

  it('keeps the create dialog open after an error', async () => {
    const user = userEvent.setup()
    mocks.createWebhook.mockRejectedValueOnce(new Error('create webhook failed'))
    renderWebhooks()
    const dialog = await openCreateForm(user)
    await fillCreateForm(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Could not create the webhook.',
    )
    expect(within(dialog).getByRole('textbox', { name: 'Name' })).toHaveValue('New hook')
    expect(within(dialog).getByRole('button', { name: 'Save' })).toHaveFocus()
  })

  it('shows edit loading state', async () => {
    const user = userEvent.setup()
    mocks.detailState = 'loading'
    renderWebhooks()
    await user.click(
      await screen.findByRole('button', { name: `Edit · ${activeHook.displayName}` }),
    )

    const dialog = await screen.findByRole('dialog', { name: 'Edit webhook' })
    expect(within(dialog).getByText('Loading')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
  })

  it('retries when webhook details fail to load', async () => {
    const user = userEvent.setup()
    mocks.detailState = 'error'
    renderWebhooks()
    await user.click(
      await screen.findByRole('button', { name: `Edit · ${activeHook.displayName}` }),
    )
    const dialog = await screen.findByRole('dialog', { name: 'Edit webhook' })

    expect(await within(dialog).findByText('Failed to load webhook details.')).toBeInTheDocument()
    mocks.detailState = 'ready'
    await user.click(within(dialog).getByRole('button', { name: 'Try again' }))
    expect(await within(dialog).findByDisplayValue(activeHook.displayName)).toBeInTheDocument()
  })

  it.each([
    { ...activeHook, workspaceId: 'other' },
    pausedHook,
    { ...activeHook, eventTypes: ['revision.ready', 'unsupported'] },
  ])('checks the latest record before editing a previously opened webhook: %#', async (detail) => {
    const user = userEvent.setup()
    const { queryClient } = renderWebhooks()
    queryClient.setDefaultOptions({ queries: { staleTime: Infinity, retry: false } })
    const edit = await screen.findByRole('button', { name: `Edit · ${activeHook.displayName}` })
    await user.click(edit)
    await screen.findByDisplayValue(activeHook.displayName)
    await user.keyboard('{Escape}')
    mocks.detail = detail
    await user.click(edit)
    expect(await screen.findByRole('alert')).toHaveTextContent('Failed to load webhook details.')
    expect(screen.queryByRole('textbox', { name: 'Name' })).toBeNull()
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled()
    expect(mocks.updateWebhook).not.toHaveBeenCalled()
  })

  it('updates an existing webhook', async () => {
    const user = userEvent.setup()
    renderWebhooks()
    await user.click(
      await screen.findByRole('button', { name: `Edit · ${activeHook.displayName}` }),
    )
    const dialog = await screen.findByRole('dialog', { name: 'Edit webhook' })
    const name = await within(dialog).findByDisplayValue(activeHook.displayName)
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    await user.clear(name)
    await user.type(name, 'Renamed hook')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(mocks.updateWebhook).toHaveBeenCalledWith({
      body: {
        active: true,
        displayName: 'Renamed hook',
        eventTypes: ['revision.ready'],
        targetUrl: activeHook.targetUrl,
      },
      path: { subscriptionId: activeHook.id },
    })
    expect(toast.success).toHaveBeenCalledWith('Webhook updated.')
  })

  async function openDeliveries(user: ReturnType<typeof userEvent.setup>) {
    await user.click(
      await screen.findByRole('button', { name: `Delivery attempts · ${activeHook.displayName}` }),
    )
    return screen.findByRole('dialog', {
      name: `Delivery attempts · ${activeHook.displayName}`,
    })
  }

  it('shows deliveries loading', async () => {
    const user = userEvent.setup()
    mocks.deliveriesState = 'loading'
    renderWebhooks()
    expect(within(await openDeliveries(user)).getByText('Loading')).toBeInTheDocument()
  })

  it('shows a deliveries load error', async () => {
    const user = userEvent.setup()
    mocks.deliveriesState = 'error'
    renderWebhooks()
    const drawer = await openDeliveries(user)
    expect(drawer).toHaveTextContent('Failed to load delivery attempts.')
    mocks.deliveriesState = 'ready'
    await user.click(within(drawer).getByRole('button', { name: 'Try again' }))
    expect(await within(drawer).findByText('Attempt 2')).toBeVisible()
  })

  it('shows the empty deliveries state', async () => {
    const user = userEvent.setup()
    mocks.deliveriesState = 'empty'
    renderWebhooks()
    const drawer = await openDeliveries(user)
    expect(drawer).toHaveTextContent('No delivery attempts yet')
    await chooseOption(user, within(drawer).getByRole('combobox', { name: 'Status' }), 'Failed')
    expect(await within(drawer).findByText('No deliveries with this status')).toBeVisible()
  })

  it('lists delivery attempts', async () => {
    const user = userEvent.setup()
    renderWebhooks()
    const drawer = await openDeliveries(user)
    expect(within(drawer).getByText('Revision ready')).toBeInTheDocument()
    expect(within(drawer).getByText('Attempt 2')).toBeInTheDocument()
    expect(within(drawer).getByText('HTTP 500')).toBeInTheDocument()
    expect(within(drawer).getByText(/connection reset/)).toBeInTheDocument()
  })

  async function askToDelete(user: ReturnType<typeof userEvent.setup>, hook = activeHook) {
    await user.click(await screen.findByRole('button', { name: `Delete · ${hook.displayName}` }))
    return screen.findByRole('dialog', { name: 'Delete webhook?' })
  }

  it('cancels webhook deletion', async () => {
    const user = userEvent.setup()
    renderWebhooks()
    const dialog = await askToDelete(user)
    expect(dialog).toHaveAccessibleDescription(/delivery is in progress/)
    expect(within(dialog).getByRole('button', { name: 'Cancel' })).toHaveFocus()
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Delete webhook?' })).not.toBeInTheDocument()
    })
    expect(mocks.deleteWebhook).not.toHaveBeenCalled()
  })

  it('deletes a webhook', async () => {
    const user = userEvent.setup()
    mocks.subscriptions = [activeHook]
    renderWebhooks()
    mocks.deleteWebhook.mockImplementationOnce(async () => {
      mocks.subscriptions = []
      return { response: { status: 204 } }
    })
    const dialog = await askToDelete(user)
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }))

    expect(mocks.deleteWebhook).toHaveBeenCalledWith({ path: { subscriptionId: activeHook.id } })
    expect(toast.success).toHaveBeenCalledWith('Webhook deleted.', expect.anything())
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Create webhook' })).toHaveFocus(),
    )
  })

  it('keeps a confirmed deletion distinct from a pause after the next request fails', async () => {
    const user = userEvent.setup()
    mocks.deleteWebhook
      .mockImplementationOnce(async () => {
        mocks.subscriptions = [{ ...activeHook, active: false, deletionPending: true }, pausedHook]
        return { response: { status: 202 } }
      })
      .mockRejectedValueOnce(new Error('interrupted'))
    const { unmount } = renderWebhooks()
    const dialog = await askToDelete(user)
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }))

    expect(await screen.findByText('Draining deliveries')).toBeInTheDocument()
    const edit = { name: `Edit · ${activeHook.displayName}` }
    expect(screen.queryByRole('button', edit)).toBeNull()
    const retry = await screen.findByRole(
      'button',
      { name: `Retry deletion · ${activeHook.displayName}` },
      { timeout: 2500 },
    )
    expect(retry).toBeEnabled()
    expect(screen.getByText('Deletion pending')).toBeInTheDocument()
    expect(screen.queryByRole('button', edit)).toBeNull()
    expect(screen.getByRole('button', { name: `Edit · ${pausedHook.displayName}` })).toBeEnabled()
    expect(screen.getAllByText('Paused')).toHaveLength(1)
    expect(toast.warning).toHaveBeenCalledTimes(1)
    expect(toast.success).not.toHaveBeenCalled()
    await user.click(retry)
    await user.keyboard('{Escape}')
    await waitFor(() => expect(retry).toHaveFocus())
    unmount()

    renderWebhooks()
    const restored = await screen.findByRole('button', {
      name: `Retry deletion · ${activeHook.displayName}`,
    })
    expect(screen.queryByRole('button', edit)).toBeNull()
    expect(screen.getAllByText('Paused')).toHaveLength(1)
    expect(screen.queryByRole('alert')).toBeNull()
    await user.click(restored)
    const confirmation = screen.getByRole('dialog')
    expect(confirmation).toHaveAccessibleDescription(/New deliveries/)
    expect(mocks.deleteWebhook).toHaveBeenCalledTimes(2)
    mocks.subscriptions = [pausedHook]
    await user.click(within(confirmation).getByRole('button', { name: 'Retry deletion' }))
    await waitFor(() => expect(screen.queryByText(activeHook.displayName)).toBeNull())
    expect(mocks.deleteWebhook).toHaveBeenCalledTimes(3)
    expect(mocks.deleteWebhook).toHaveBeenLastCalledWith({
      path: { subscriptionId: activeHook.id },
    })
  })

  it('prevents editing when the detail read discovers a pending deletion', async () => {
    const user = userEvent.setup()
    mocks.detail = { ...activeHook, active: false, deletionPending: true }
    renderWebhooks()
    const edit = { name: `Edit · ${activeHook.displayName}` }
    await user.click(await screen.findByRole('button', edit))
    const dialog = await screen.findByRole('dialog', { name: 'Deletion pending' })
    expect(dialog).toHaveAccessibleDescription(/Ready notifier/)
    expect(within(dialog).queryByRole('textbox')).toBeNull()
    expect(within(dialog).queryByRole('button', { name: 'Save' })).toBeNull()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.getByRole('searchbox')).toHaveFocus())
    expect(screen.queryByRole('button', edit)).toBeNull()
    expect(
      screen.getByRole('button', { name: `Retry deletion · ${activeHook.displayName}` }),
    ).toBeEnabled()
    expect(mocks.updateWebhook).not.toHaveBeenCalled()
    expect(mocks.deleteWebhook).not.toHaveBeenCalled()
  })

  it('does not treat an unexpected response as permission to repeat deletion', async () => {
    const user = userEvent.setup()
    mocks.deleteWebhook.mockResolvedValueOnce({ response: { status: 200 } })
    renderWebhooks()
    const dialog = await askToDelete(user)
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }))
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Could not delete the webhook.',
    )
    await user.keyboard('{Escape}')
    expect(
      await screen.findByRole('button', { name: `Edit · ${activeHook.displayName}` }),
    ).toBeEnabled()
    expect(mocks.deleteWebhook).toHaveBeenCalledTimes(1)
    expect(toast.warning).not.toHaveBeenCalled()
    expect(toast.success).not.toHaveBeenCalled()
  })

  it('stops the accepted deletion when the session cache is cleared', async () => {
    const user = userEvent.setup()
    mocks.deleteWebhook.mockResolvedValueOnce({ response: { status: 202 } })
    const { queryClient, unmount } = renderWebhooks()
    const dialog = await askToDelete(user)
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }))
    await screen.findByText('Draining deliveries')
    const [request] = queryClient.getMutationCache().getAll()
    unmount()
    queryClient.clear()
    await waitFor(() => expect(request?.state.status).toBe('error'), { timeout: 2500 })
    expect(mocks.deleteWebhook).toHaveBeenCalledTimes(1)
    expect(queryClient.getQueryCache().getAll()).toHaveLength(0)
  })

  it('keeps interrupted deletions distinct across filters, workspaces and navigation', async () => {
    const user = userEvent.setup()
    const { queryClient, unmount } = renderWebhooks()
    for (const hook of [activeHook, pausedHook]) {
      mocks.deleteWebhook
        .mockResolvedValueOnce({ response: { status: 202 } })
        .mockRejectedValueOnce(new Error('interrupted'))
      const dialog = await askToDelete(user, hook)
      await user.click(within(dialog).getByRole('button', { name: 'Delete' }))
      await screen.findByRole(
        'button',
        { name: `Retry deletion · ${hook.displayName}` },
        { timeout: 2500 },
      )
    }
    await user.type(screen.getByRole('searchbox'), 'unrelated')
    expect(screen.getByText('No matching webhooks')).toBeVisible()
    expect(screen.getAllByRole('button', { name: /^Retry deletion/ })).toHaveLength(2)
    unmount()
    mocks.appWorkspace = { id: 'other', name: 'Other' }
    mocks.subscriptions = [{ ...activeHook, workspaceId: 'other' }]
    const other = renderWebhooks(queryClient)
    await screen.findByText(activeHook.displayName)
    expect(screen.queryByRole('button', { name: /^Retry deletion/ })).toBeNull()
    other.unmount()
    mocks.appWorkspace = workspace
    mocks.subscriptions = [{ ...activeHook, active: false }, pausedHook]
    renderWebhooks(queryClient)
    await user.click(
      await screen.findByRole('button', { name: `Retry deletion · ${pausedHook.displayName}` }),
    )
    const confirm = screen.getByRole('dialog')
    expect(confirm).toHaveAccessibleDescription(/Delete notifier/)
    mocks.subscriptions = [{ ...activeHook, active: false }]
    await user.click(within(confirm).getByRole('button', { name: 'Retry deletion' }))
    expect(mocks.deleteWebhook).toHaveBeenLastCalledWith({
      path: { subscriptionId: pausedHook.id },
    })
    expect(
      await screen.findByRole('button', { name: `Retry deletion · ${activeHook.displayName}` }),
    ).toBeEnabled()
    expect(screen.queryByText(pausedHook.displayName)).toBeNull()
    expect(screen.queryByText('Paused')).toBeNull()
  })
})
