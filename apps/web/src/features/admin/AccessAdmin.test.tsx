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
  CatalogWorkspaceResponse,
  TokenResponse,
} from '@/shared/api/generated'
import AccessAdmin from './AccessAdmin'

const catalogWorkspace: CatalogWorkspaceResponse = {
  displayName: 'Workspace One',
  id: 'workspace-1',
  lifecycleState: 'active',
  slug: 'workspace-one',
}

const mintLibrary = {
  displayName: 'Library One',
  id: 'library-1',
  slug: 'library-one',
  workspaceId: catalogWorkspace.id,
} as CatalogLibraryResponse

const activeToken: TokenResponse = {
  expiresAt: '2099-01-01T16:42:17.125Z',
  grants: [],
  issuer: { displayLabel: 'Ada Lovelace', principalId: 'user-self' },
  label: 'Active automation',
  lastUsedAt: '2026-08-01T00:00:00Z',
  principalId: 'token-active',
  scope: {
    kind: 'workspace',
    libraries: [],
    workspace: { displayName: catalogWorkspace.displayName, id: catalogWorkspace.id },
  },
  status: 'active',
  tokenPrefix: 'irn_act',
}

const expiredToken: TokenResponse = {
  expiresAt: '2020-01-01T00:00:00Z',
  grants: [],
  label: 'Expired reader',
  principalId: 'token-expired',
  scope: {
    kind: 'library',
    libraries: [
      {
        displayName: mintLibrary.displayName,
        id: mintLibrary.id,
        workspaceId: catalogWorkspace.id,
      },
    ],
    workspace: { displayName: catalogWorkspace.displayName, id: catalogWorkspace.id },
  },
  status: 'active',
  tokenPrefix: 'irn_exp',
}

const revokedToken: TokenResponse = {
  grants: [],
  label: 'Revoked writer',
  principalId: 'token-revoked',
  revokedAt: '2026-07-01T00:00:00Z',
  scope: {
    kind: 'workspace',
    libraries: [],
    workspace: { displayName: catalogWorkspace.displayName, id: catalogWorkspace.id },
  },
  status: 'revoked',
  tokenPrefix: 'irn_rev',
}

const mocks = vi.hoisted(() => {
  const state: {
    detailState: 'loading' | 'error' | 'ready'
    mintPending: boolean
    listState: 'loading' | 'error' | 'ready'
    tokens: TokenResponse[]
  } = {
    detailState: 'ready',
    mintPending: false,
    listState: 'ready',
    tokens: [],
  }
  return {
    ...state,
    deleteToken: vi.fn(),
    libraries: vi.fn(),
    workspaces: vi.fn(),
    mintToken: vi.fn(),
    patchToken: vi.fn(),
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
    activeWorkspace: { id: 'workspace-1', name: 'Workspace One' },
    locale: 'en',
  }),
}))

vi.mock('./api/access', () => ({
  useAccessMutations: () => ({
    deleteToken: { isPending: false, mutate: mocks.deleteToken, reset: vi.fn() },
    mintToken: { isPending: mocks.mintPending, mutate: mocks.mintToken },
    patchToken: { isPending: false, mutate: mocks.patchToken },
  }),
}))

vi.mock('@/shared/api', async () => ({
  ...(await import('@/shared/api/runtime')),
  Catalog: {
    listCatalogLibraries: async ({
      path,
      query,
    }: {
      path: { workspaceId: string }
      query: { offset: number }
    }) => ({ data: await mocks.libraries(path.workspaceId, query.offset) }),
  },
  queries: {
    listCatalogLibrariesQueryKey: ({ path }: { path: { workspaceId: string } }) => [
      { _id: 'listCatalogLibraries', path },
    ],
    getIamTokenOptions: ({ path }: { path: { tokenId: string } }) => ({
      queryFn: async () => {
        if (mocks.detailState === 'loading') return await new Promise(() => undefined)
        if (mocks.detailState === 'error') throw new Error('token detail failed')
        return mocks.tokens.find((token) => token.principalId === path.tokenId) ?? activeToken
      },
      queryKey: ['admin', 'iam-token', path.tokenId],
    }),
    listCatalogWorkspacesOptions: () => ({
      queryFn: mocks.workspaces,
      queryKey: ['admin', 'access-workspaces'],
    }),
    listIamTokensOptions: () => ({
      queryFn: async () => {
        if (mocks.listState === 'loading') return await new Promise(() => undefined)
        if (mocks.listState === 'error') throw new Error('tokens failed')
        return mocks.tokens
      },
      queryKey: ['admin', 'iam-tokens'],
    }),
  },
}))

function renderAccess() {
  const queryClient = new QueryClient({
    defaultOptions: { mutations: { retry: false }, queries: { retry: false } },
  })
  const router = createMemoryRouter([{ element: <AccessAdmin />, path: '/admin/access' }], {
    initialEntries: ['/admin/access'],
  })
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  )
  return queryClient
}

function tokenTable(): HTMLElement {
  return screen.getByRole('table', { name: 'API tokens' })
}

function activeTokenButton() {
  return within(tokenTable()).getByRole('button', { name: activeToken.label })
}

async function waitForTokenList() {
  await screen.findByText(mocks.tokens[0]?.label ?? 'No tokens yet')
}

async function openMint(user: ReturnType<typeof userEvent.setup>) {
  await user.click(await screen.findByRole('button', { name: 'Create token' }))
  return within(await screen.findByRole('dialog', { name: 'Create token' }))
}

describe('AccessAdmin', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    mocks.listState = 'ready'
    mocks.detailState = 'ready'
    mocks.mintPending = false
    mocks.libraries.mockResolvedValue({
      items: [mintLibrary],
      limit: 100,
      offset: 0,
      totalCount: 1,
    })
    mocks.workspaces.mockResolvedValue([catalogWorkspace])
    mocks.tokens = [activeToken, expiredToken, revokedToken]
    mocks.mintToken.mockImplementation((_variables, options) => {
      options?.onSuccess?.({ token: 'plaintext-token-value' })
    })
    mocks.patchToken.mockImplementation((_variables, options) => options?.onSuccess?.({}))
    mocks.deleteToken.mockImplementation((_variables, options) => options?.onSuccess?.({}))
    await i18n.changeLanguage('en')
  })

  it('shows the loading state', async () => {
    mocks.listState = 'loading'
    renderAccess()
    expect(await screen.findByText('Loading')).toBeInTheDocument()
  })

  it('retries after a token list failure', async () => {
    const user = userEvent.setup()
    mocks.listState = 'error'
    renderAccess()

    expect(await screen.findByRole('alert')).toHaveTextContent('Failed to load tokens')
    mocks.listState = 'ready'
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    await waitForTokenList()
    expect(within(tokenTable()).getByText(activeToken.label)).toBeInTheDocument()
  })

  it('shows the empty token directory', async () => {
    mocks.tokens = []
    renderAccess()
    expect(await screen.findByText('No tokens yet')).toBeVisible()
    expect(screen.queryByRole('searchbox')).toBeNull()
    expect(screen.queryByRole('table')).toBeNull()
  })

  it('lists tokens in active, expired, and revoked statuses', async () => {
    renderAccess()

    await waitForTokenList()
    expect(within(tokenTable()).getByText(activeToken.label)).toBeInTheDocument()
    expect(within(tokenTable()).getByText(expiredToken.label)).toBeInTheDocument()
    expect(within(tokenTable()).getByText(revokedToken.label)).toBeInTheDocument()
    expect(screen.getAllByText('Active').length).toBeGreaterThan(0)
    expect(screen.getAllByText('Expired').length).toBeGreaterThan(0)
    expect(screen.getAllByText('revoked').length).toBeGreaterThan(0)
  })

  it('filters by selectable status values in the common column menu', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()

    await user.click(
      within(screen.getByRole('columnheader', { name: /Status/ })).getByRole('button', {
        name: /Values in Status/,
      }),
    )
    const statusFilter = screen.getByRole('dialog', { name: 'Status' })
    await user.click(within(statusFilter).getByRole('checkbox', { name: /^Expired/ }))
    await user.keyboard('{Escape}')
    expect(screen.getAllByText(expiredToken.label).length).toBeGreaterThan(0)
    expect(screen.queryByText(activeToken.label)).not.toBeInTheDocument()
    expect(screen.queryByText(revokedToken.label)).not.toBeInTheDocument()
  })

  it('filters tokens by search', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()

    await user.type(screen.getByRole('searchbox'), 'revoked')
    expect(screen.getAllByText(revokedToken.label).length).toBeGreaterThan(0)
    expect(screen.queryByText(activeToken.label)).not.toBeInTheDocument()
  })

  it('shows token details loading', async () => {
    const user = userEvent.setup()
    mocks.detailState = 'loading'
    renderAccess()
    await waitForTokenList()
    await user.click(activeTokenButton())

    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    expect(within(drawer).getByText('Loading')).toBeInTheDocument()
  })

  it('can retry loading token details after an error', async () => {
    const user = userEvent.setup()
    mocks.detailState = 'error'
    renderAccess()
    await waitForTokenList()
    await user.click(activeTokenButton())

    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    expect(await within(drawer).findByText('Failed to load token details.')).toBeInTheDocument()
    mocks.detailState = 'ready'
    await user.click(within(drawer).getByRole('button', { name: 'Try again' }))
    expect(await within(drawer).findByDisplayValue(activeToken.label)).toBeInTheDocument()
  })

  it('does not expose cached actions after a failed or mismatched detail refresh', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()
    await user.click(activeTokenButton())
    await screen.findByDisplayValue(activeToken.label)
    await user.keyboard('{Escape}')
    mocks.detailState = 'error'
    await user.click(activeTokenButton())
    const drawer = within(await screen.findByRole('dialog', { name: activeToken.label }))
    await drawer.findByText('Failed to load token details.')
    expect(drawer.queryByRole('button', { name: 'Revoke & delete' })).toBeNull()
    mocks.detailState = 'ready'
    mocks.tokens = [revokedToken]
    await user.keyboard('{Escape}')
    await user.click(screen.getByRole('button', { name: revokedToken.label }))
    await screen.findByDisplayValue(revokedToken.label)
    await user.keyboard('{Escape}')
    mocks.tokens = []
    await user.click(screen.getByRole('button', { name: revokedToken.label }))
    await screen.findByText('Failed to load token details.')
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Revoke & delete' })).toBeNull()
  })

  it('opens the token from a cell without adding a details column', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()
    expect(within(tokenTable()).queryByRole('columnheader', { name: 'Details' })).toBeNull()
    const row = within(tokenTable()).getByRole('row', { name: /Active automation/ })
    await user.click(within(row).getByRole('cell', { name: 'Workspace · Workspace One' }))

    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    expect(await within(drawer).findByText(activeToken.tokenPrefix)).toBeInTheDocument()
    expect(within(drawer).getByText(activeToken.principalId)).toBeInTheDocument()
    expect(within(drawer).getByDisplayValue(activeToken.label)).toBeInTheDocument()
    expect(within(drawer).getByRole('button', { name: 'Save' })).toBeDisabled()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(activeTokenButton()).toHaveFocus())
  })

  it('opens from the token name and restores keyboard focus on close', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()

    const opener = activeTokenButton()
    opener.focus()
    await user.keyboard('{Enter}')
    expect(await screen.findByRole('dialog', { name: activeToken.label })).toBeVisible()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(opener).toHaveFocus())
  })

  it('does not patch a token with an empty label', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()
    await user.click(activeTokenButton())
    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    const label = await within(drawer).findByDisplayValue(activeToken.label)
    await user.clear(label)

    expect(within(drawer).getByRole('button', { name: 'Save' })).toBeDisabled()
    expect(mocks.patchToken).not.toHaveBeenCalled()
  })

  it('patches a token label without truncating the expiration time', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()
    await user.click(activeTokenButton())
    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    const label = await within(drawer).findByDisplayValue(activeToken.label)
    await user.clear(label)
    await user.type(label, 'Renamed token')
    await user.click(within(drawer).getByRole('button', { name: 'Save' }))

    expect(mocks.patchToken).toHaveBeenCalledWith(
      {
        body: { expiresAt: activeToken.expiresAt, label: 'Renamed token' },
        path: { tokenId: activeToken.principalId },
      },
      expect.objectContaining({ onSuccess: expect.any(Function), onError: expect.any(Function) }),
    )
    expect(toast.success).toHaveBeenCalledWith('Token updated.')
  })

  it('explains a failed token patch', async () => {
    const user = userEvent.setup()
    mocks.patchToken.mockImplementation((_variables, options) => {
      options?.onError?.(new Error('patch failed'))
    })
    renderAccess()
    await waitForTokenList()
    await user.click(activeTokenButton())
    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    await user.type(await within(drawer).findByDisplayValue(activeToken.label), ' updated')
    await user.click(within(drawer).getByRole('button', { name: 'Save' }))

    expect(toast.error).toHaveBeenCalledWith('Failed to update token.')
  })

  it('cancels token revocation', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()
    await user.click(activeTokenButton())
    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    const opener = await within(drawer).findByRole('button', { name: 'Revoke & delete' })
    await user.click(opener)
    const confirm = await screen.findByRole('dialog', { name: 'Revoke and delete token' })
    expect(confirm).toHaveAccessibleDescription(/Active automation.*lose access immediately/)
    expect(within(confirm).getByRole('button', { name: 'Cancel' })).toHaveFocus()
    await user.click(within(confirm).getByRole('button', { name: 'Cancel' }))

    await waitFor(() => {
      expect(
        screen.queryByRole('dialog', { name: 'Revoke and delete token' }),
      ).not.toBeInTheDocument()
    })
    expect(mocks.deleteToken).not.toHaveBeenCalled()
    await waitFor(() => expect(opener).toHaveFocus())
  })

  it('revokes a token', async () => {
    const user = userEvent.setup()
    const client = renderAccess()
    mocks.deleteToken.mockImplementationOnce((_variables, options) => {
      client.setQueryData(['admin', 'iam-tokens'], [expiredToken, revokedToken])
      options.onSuccess()
    })
    await waitForTokenList()
    const search = screen.getByRole('searchbox')
    await user.type(search, activeToken.label)
    await user.click(activeTokenButton())
    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    await user.click(await within(drawer).findByRole('button', { name: 'Revoke & delete' }))
    const confirm = await screen.findByRole('dialog', { name: 'Revoke and delete token' })
    await user.click(within(confirm).getByRole('button', { name: 'Revoke & delete' }))

    expect(mocks.deleteToken).toHaveBeenCalledWith(
      { path: { tokenId: activeToken.principalId } },
      expect.objectContaining({ onSuccess: expect.any(Function) }),
    )
    expect(toast.success).toHaveBeenCalledWith('Token revoked and deleted.')
    await waitFor(() => expect(search).toHaveFocus())
    expect(search).toHaveValue(activeToken.label)
  })

  it('blocks editing behind confirmation, then returns to the intact draft on cancel', async () => {
    const user = userEvent.setup()
    renderAccess()
    await waitForTokenList()
    await user.click(activeTokenButton())
    const drawer = await screen.findByRole('dialog', { name: activeToken.label })
    const label = await within(drawer).findByRole('textbox', { name: 'Label' })
    const revoke = within(drawer).getByRole('button', { name: 'Revoke & delete' })
    const save = within(drawer).getByRole('button', { name: 'Save' })
    await user.type(label, ' A')
    await user.click(revoke)
    const confirm = await screen.findByRole('dialog', { name: 'Revoke and delete token' })
    expect(confirm).toBeVisible()
    expect(save).toBeDisabled()
    expect(revoke).toBeDisabled()
    await user.keyboard('{Escape}')
    await waitFor(() => expect(revoke).toHaveFocus())
    expect(label).toHaveValue(`${activeToken.label} A`)
    expect(save).toBeEnabled()
    expect(mocks.patchToken).not.toHaveBeenCalled()
    expect(mocks.deleteToken).not.toHaveBeenCalled()
  })

  it('blocks minting until the form is complete', async () => {
    const user = userEvent.setup()
    renderAccess()
    const form = await openMint(user)
    const label = form.getByRole('textbox', { name: 'Label' })
    expect(label).toHaveFocus()
    expect(label).toBeRequired()
    expect(form.getAllByRole('checkbox')).toHaveLength(12)
    const submit = form.getByRole('button', { name: 'Create token' })
    expect(submit).toBeDisabled()
    await waitFor(() => expect(submit).toHaveAccessibleDescription('Enter a token label.'))
    await user.type(label, 'Reports')
    expect(submit).toHaveAccessibleDescription('Select at least one permission.')
    expect(mocks.libraries).not.toHaveBeenCalled()
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')
    await waitFor(() => expect(submit).toHaveAccessibleDescription('Select at least one library.'))
    expect(mocks.mintToken).not.toHaveBeenCalled()
  })

  it('mints a workspace token, reveals it, copies it, and closes', async () => {
    const user = userEvent.setup()
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    })
    renderAccess()
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'CI token')
    await user.click(form.getByRole('checkbox', { name: 'Workspace read' }))
    await user.click(form.getByRole('button', { name: 'Create token' }))

    expect(mocks.mintToken).toHaveBeenCalledWith(
      {
        body: expect.objectContaining({
          label: 'CI token',
          libraryIds: [],
          permissionKinds: ['workspace_read'],
          workspaceId: catalogWorkspace.id,
        }),
      },
      expect.objectContaining({ onSuccess: expect.any(Function), onError: expect.any(Function) }),
    )
    const reveal = await screen.findByRole('dialog', { name: 'Token created' })
    expect(within(reveal).getByText('plaintext-token-value')).toBeInTheDocument()
    await user.click(within(reveal).getByRole('button', { name: 'Hide token' }))
    expect(within(reveal).queryByText('plaintext-token-value')).toBeNull()
    await user.click(within(reveal).getByRole('button', { name: 'Show token' }))
    await user.click(within(reveal).getByRole('button', { name: 'Copy' }))
    expect(writeText).toHaveBeenCalledWith('plaintext-token-value')
    expect(toast.success).toHaveBeenCalledWith('Copied')
    await user.click(within(reveal).getByRole('button', { name: 'Done' }))
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Token created' })).not.toBeInTheDocument()
    })
  })

  it('keeps only shared permissions when narrowing the token to a library', async () => {
    const user = userEvent.setup()
    renderAccess()
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Library reader')
    await user.click(form.getByRole('checkbox', { name: 'Workspace read' }))
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')
    expect(form.queryByRole('checkbox', { name: 'Workspace read' })).not.toBeInTheDocument()
    expect(form.getByRole('checkbox', { name: 'Library read + export' })).toBeChecked()
    const submit = form.getByRole('button', { name: 'Create token' })
    expect(submit).toBeDisabled()
    const permissions = within(form.getByRole('group', { name: 'Permissions' }))
    expect(permissions.getAllByRole('checkbox')).toHaveLength(7)
    await user.click(await form.findByRole('checkbox', { name: mintLibrary.displayName }))
    await user.click(submit)
    expect(mocks.mintToken.mock.calls[0]?.[0]?.body).toMatchObject({
      libraryIds: [mintLibrary.id],
      permissionKinds: ['library_read'],
    })
  })

  it('keeps only shared permissions when narrowing the token to a library', async () => {
    const user = userEvent.setup()
    renderAccess()
    await user.click(await screen.findByRole('button', { name: 'Create token' }))
    const form = within(await screen.findByRole('dialog', { name: 'Create token' }))
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Library reader')
    await user.click(form.getByRole('checkbox', { name: 'Workspace read' }))
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')
    expect(form.queryByRole('checkbox', { name: 'Workspace read' })).not.toBeInTheDocument()
    expect(form.getByRole('checkbox', { name: 'Library read + export' })).toBeChecked()
    const submit = form.getByRole('button', { name: 'Create token' })
    expect(submit).toBeDisabled()
    await user.click(await form.findByRole('checkbox', { name: mintLibrary.displayName }))
    await user.click(submit)
    expect(mocks.mintToken.mock.calls[0]?.[0]?.body).toMatchObject({
      libraryIds: [mintLibrary.id],
      permissionKinds: ['library_read'],
    })
  })

  it('reads libraries beyond the first catalog page and selects one', async () => {
    const user = userEvent.setup()
    const farLibrary = {
      ...mintLibrary,
      id: 'library-far',
      displayName: 'Far Library',
      slug: 'far-library',
    }
    const items = [
      ...Array.from({ length: 100 }, (_, index) => ({
        ...mintLibrary,
        id: `library-${index}`,
        displayName: `Filler ${index}`,
        slug: `filler-${index}`,
      })),
      farLibrary,
    ]
    mocks.libraries.mockImplementation(async (_workspaceId, offset = 0) => ({
      items: items.slice(offset, offset + 100),
      limit: 100,
      offset,
      totalCount: items.length,
    }))
    renderAccess()
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Far reader')
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')

    await user.click(await form.findByRole('checkbox', { name: farLibrary.displayName }))
    expect(mocks.libraries.mock.calls.map(([, offset]) => offset)).toEqual([0, 100])
    await user.click(form.getByRole('button', { name: 'Create token' }))
    expect(mocks.mintToken.mock.calls[0]?.[0]?.body).toMatchObject({
      libraryIds: [farLibrary.id],
    })
  })

  it('hides a single library until the next page makes the choice complete', async () => {
    const user = userEvent.setup()
    const first = { ...mintLibrary, id: 'shared-a', displayName: 'Shared', slug: 'shared-a' }
    const second = { ...mintLibrary, id: 'shared-b', displayName: 'Shared', slug: 'shared-b' }
    let resolvePage: ((value: unknown) => void) | undefined
    let requested = false
    mocks.libraries.mockImplementation(async (_workspaceId, offset = 0) => {
      if (offset === 0) {
        return { items: [first], limit: 100, offset: 0, totalCount: 2 }
      }
      requested = true
      return await new Promise((resolve) => {
        resolvePage = resolve
      })
    })
    renderAccess()
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Shared reader')
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')

    await waitFor(() => expect(requested).toBe(true))
    expect(form.queryByRole('checkbox', { name: /Shared/ })).toBeNull()
    expect(form.getByRole('button', { name: 'Create token' })).toBeDisabled()
    resolvePage?.({ items: [second], limit: 100, offset: 1, totalCount: 2 })

    expect(await form.findByRole('checkbox', { name: 'Shared · shared-a' })).toBeVisible()
    await user.click(form.getByRole('checkbox', { name: 'Shared · shared-b' }))
    expect(form.getByRole('button', { name: 'Create token' })).toBeEnabled()
  })

  it('blocks a stale single library while its cached catalog refreshes', async () => {
    const user = userEvent.setup()
    const first = { ...mintLibrary, id: 'shared-a', displayName: 'Shared', slug: 'shared-a' }
    const second = { ...mintLibrary, id: 'shared-b', displayName: 'Shared', slug: 'shared-b' }
    let resolveRefresh: ((value: unknown) => void) | undefined
    const client = renderAccess()
    act(() => {
      client.setQueryData(
        [
          ...queries.listCatalogLibrariesQueryKey({ path: { workspaceId: catalogWorkspace.id } }),
          'complete',
        ],
        [first],
      )
    })
    mocks.libraries.mockImplementation(async (_workspaceId, offset = 0) => {
      if (offset === 0) {
        return await new Promise((resolve) => {
          resolveRefresh = resolve
        })
      }
      return { items: [second], limit: 100, offset, totalCount: 2 }
    })
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Shared reader')
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')
    await user.click(form.getByRole('checkbox', { name: 'Shared' }))

    const callsBefore = mocks.libraries.mock.calls.length
    void client.invalidateQueries({
      queryKey: [
        ...queries.listCatalogLibrariesQueryKey({ path: { workspaceId: catalogWorkspace.id } }),
        'complete',
      ],
    })
    await waitFor(() => expect(mocks.libraries.mock.calls.length).toBe(callsBefore + 1))
    expect(form.queryByRole('checkbox', { name: /Shared/ })).toBeNull()
    expect(form.getByRole('button', { name: 'Create token' })).toBeDisabled()
    resolveRefresh?.({ items: [first], limit: 100, offset: 0, totalCount: 2 })

    expect(await form.findByRole('checkbox', { name: 'Shared · shared-a' })).toBeVisible()
    expect(form.getByRole('checkbox', { name: 'Shared · shared-b' })).toBeVisible()
    expect(mocks.mintToken).not.toHaveBeenCalled()
  })

  it('selects the chosen one of two identically named libraries', async () => {
    const user = userEvent.setup()
    const first = { ...mintLibrary, id: 'library-a', displayName: 'Shared', slug: 'shared-a' }
    const second = { ...mintLibrary, id: 'library-b', displayName: 'Shared', slug: 'shared-b' }
    mocks.libraries.mockImplementation(async (_workspaceId, offset = 0) => ({
      items: [first, second].slice(offset, offset + 100),
      limit: 100,
      offset,
      totalCount: 2,
    }))
    renderAccess()
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Shared reader')
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')
    await user.click(await form.findByRole('checkbox', { name: 'Shared · shared-b' }))
    await user.click(form.getByRole('button', { name: 'Create token' }))

    expect(mocks.mintToken.mock.calls[0]?.[0]?.body).toMatchObject({
      libraryIds: [second.id],
    })
  })

  it('keeps the draft on retry and distinguishes missing libraries from a failed read', async () => {
    const user = userEvent.setup()
    mocks.workspaces.mockRejectedValueOnce(new Error('workspace error'))
    mocks.libraries
      .mockRejectedValueOnce(new Error('library error'))
      .mockResolvedValueOnce({ items: [], limit: 100, offset: 0, totalCount: 0 })
    renderAccess()
    const form = await openMint(user)
    const submit = form.getByRole('button', { name: 'Create token' })
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Weekly report')
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    expect(submit).toBeDisabled()
    expect(form.getByRole('alert')).toHaveTextContent('Could not load workspaces.')
    await user.click(form.getByRole('button', { name: 'Try again' }))
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')
    expect(await form.findByRole('alert')).toHaveTextContent('Failed to load libraries')
    expect(form.queryByText('No libraries available')).toBeNull()
    await user.click(form.getByRole('button', { name: 'Try again' }))
    expect(await form.findByText('No libraries available')).toBeVisible()
    expect(form.getByRole('textbox', { name: 'Label' })).toHaveValue('Weekly report')
    expect(submit).toBeDisabled()
  })

  it('retains hidden selections while searching, but clears them on workspace, scope and dialog changes', async () => {
    const user = userEvent.setup()
    const second = { ...catalogWorkspace, id: 'workspace-2', displayName: 'Another workspace' }
    const items = Array.from({ length: 10 }, (_, index) => ({
      ...mintLibrary,
      id: `library-${index}`,
      displayName: `Team ${index}`,
    }))
    mocks.workspaces.mockResolvedValue([catalogWorkspace, second])
    mocks.libraries.mockImplementation(async (_workspaceId, offset = 0) => ({
      items: items.slice(offset, offset + 100),
      limit: 100,
      offset,
      totalCount: items.length,
    }))
    renderAccess()
    const form = await openMint(user)
    const submit = form.getByRole('button', { name: 'Create token' })
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Read reports')
    const scope = form.getByRole('combobox', { name: 'Scope' })
    await chooseOption(user, scope, 'Library')
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    await user.click(await form.findByRole('checkbox', { name: 'Team 2' }))
    const search = form.getByRole('searchbox', { name: 'Search libraries' })
    await user.type(search, 'Team 4')
    await user.click(form.getByRole('checkbox', { name: 'Team 4' }))
    expect(form.getByText('2 selected')).toBeVisible()
    await user.type(search, 'x')
    expect(form.getByText('No matches')).toBeVisible()
    await user.clear(search)
    expect(form.getByRole('checkbox', { name: 'Team 2' })).toBeChecked()
    expect(form.getByRole('checkbox', { name: 'Team 4' })).toBeChecked()
    expect(submit).toBeEnabled()
    await chooseOption(user, scope, 'Workspace')
    await chooseOption(user, scope, 'Library')
    expect(submit).toBeDisabled()
    expect(await form.findByRole('checkbox', { name: 'Team 2' })).not.toBeChecked()
    await user.click(form.getByRole('checkbox', { name: 'Team 4' }))
    await chooseOption(user, form.getByRole('combobox', { name: 'Workspace' }), second.displayName)
    expect(await form.findByRole('alert')).toHaveTextContent('Failed to load libraries')
    expect(form.queryByRole('checkbox', { name: 'Team 4' })).toBeNull()
    expect(submit).toBeDisabled()
    await chooseOption(
      user,
      form.getByRole('combobox', { name: 'Workspace' }),
      catalogWorkspace.displayName,
    )
    expect(await form.findByRole('checkbox', { name: 'Team 4' })).not.toBeChecked()
    await user.click(form.getByRole('button', { name: 'Cancel' }))
    const fresh = await openMint(user)
    expect(fresh.getByRole('textbox', { name: 'Label' })).toHaveValue('')
    expect(fresh.getByRole('combobox', { name: 'Scope' })).toHaveTextContent('Workspace')
    expect(fresh.getByRole('checkbox', { name: 'Library read + export' })).not.toBeChecked()
    expect(mocks.mintToken).not.toHaveBeenCalled()
  })

  it('blocks stale selections when the library disappears during a refresh', async () => {
    const user = userEvent.setup()
    const client = renderAccess()
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Library reader')
    await chooseOption(user, form.getByRole('combobox', { name: 'Scope' }), 'Library')
    await user.click(form.getByRole('checkbox', { name: 'Library read + export' }))
    await user.click(await form.findByRole('checkbox', { name: mintLibrary.displayName }))
    const submit = form.getByRole('button', { name: 'Create token' })
    expect(submit).toBeEnabled()
    const replacement = { ...mintLibrary, id: 'replacement', displayName: 'Replacement' }
    mocks.libraries.mockResolvedValueOnce({
      items: [replacement],
      limit: 100,
      offset: 0,
      totalCount: 1,
    })
    await client.invalidateQueries({
      queryKey: queries.listCatalogLibrariesQueryKey({
        path: { workspaceId: catalogWorkspace.id },
      }),
    })
    const reset = await form.findByRole('button', { name: 'Clear library selection' })
    expect(submit).toBeDisabled()
    await user.click(reset)
    expect(submit).toBeDisabled()
    await user.click(form.getByRole('checkbox', { name: replacement.displayName }))
    expect(submit).toBeEnabled()
    expect(mocks.mintToken).not.toHaveBeenCalled()
  })

  it('cannot dismiss the one-time result while creation is in progress', async () => {
    const user = userEvent.setup()
    mocks.mintPending = true
    renderAccess()
    const form = await openMint(user)
    expect(form.getByRole('button', { name: 'Cancel' })).toBeDisabled()
    expect(form.getByRole('button', { name: 'Close' })).toBeDisabled()
    await user.keyboard('{Escape}')
    expect(screen.getByRole('dialog', { name: 'Create token' })).toBeVisible()
  })

  it('omits expiresAt when minting a never-expiring token', async () => {
    const user = userEvent.setup()
    renderAccess()
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'Forever')
    await chooseOption(user, form.getByRole('combobox', { name: 'Expiry' }), 'Never')
    await user.click(form.getByRole('checkbox', { name: 'Workspace read' }))
    await user.click(form.getByRole('button', { name: 'Create token' }))

    const body = mocks.mintToken.mock.calls[0]?.[0]?.body as Record<string, unknown>
    expect(body).toMatchObject({
      label: 'Forever',
      libraryIds: [],
      permissionKinds: ['workspace_read'],
      workspaceId: catalogWorkspace.id,
    })
    expect(body).not.toHaveProperty('expiresAt')
  })

  it('explains a failed mint', async () => {
    const user = userEvent.setup()
    mocks.mintToken.mockImplementation((_variables, options) => {
      options?.onError?.(new Error('mint failed'))
    })
    renderAccess()
    const form = await openMint(user)
    await user.type(form.getByRole('textbox', { name: 'Label' }), 'CI token')
    await user.click(form.getByRole('checkbox', { name: 'Workspace read' }))
    await user.click(form.getByRole('button', { name: 'Create token' }))

    expect(toast.error).toHaveBeenCalledWith('Failed to create token')
    expect(screen.getByRole('dialog', { name: 'Create token' })).toBeInTheDocument()
  })
})
