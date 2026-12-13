import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryRouter, RouterProvider } from 'react-router-dom'
import { toast } from 'sonner'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'
import type { CatalogWorkspaceResponse, TokenResponse } from '@/shared/api/generated'
import AccessAdmin from './AccessAdmin'

const workspace: CatalogWorkspaceResponse = {
  displayName: 'Workspace One',
  id: 'workspace-1',
  lifecycleState: 'active',
  slug: 'workspace-one',
}

function token(principalId: string, label: string): TokenResponse {
  return {
    grants: [],
    label,
    principalId,
    scope: {
      kind: 'workspace',
      libraries: [],
      workspace: { displayName: workspace.displayName, id: workspace.id },
    },
    status: 'active',
    tokenPrefix: `irn_${principalId}`,
  }
}

const mocks = vi.hoisted(() => ({
  delete: vi.fn(),
  getToken: vi.fn(),
  listLibraries: vi.fn(),
  listTokens: vi.fn(),
  listWorkspaces: vi.fn(),
  mint: vi.fn(),
  patch: vi.fn(),
}))

vi.mock('sonner', () => ({
  toast: {
    error: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
  },
}))

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => ({
    activeWorkspace: { id: workspace.id, name: workspace.displayName },
    locale: 'en',
  }),
}))

vi.mock('@/shared/api', async () => ({
  ...(await import('@/shared/api/runtime')),
  Catalog: {
    listCatalogLibraries: async ({ path }: { path: { workspaceId: string } }) => ({
      data: await mocks.listLibraries(path.workspaceId),
    }),
  },
  queries: {
    listCatalogLibrariesQueryKey: ({ path }: { path: { workspaceId: string } }) => [
      { _id: 'listCatalogLibraries', path },
    ],
    deleteIamTokenMutation: () => ({ mutationFn: mocks.delete }),
    getIamTokenOptions: ({ path }: { path: { tokenId: string } }) => ({
      queryFn: () => mocks.getToken(path.tokenId),
      queryKey: ['admin', 'iam-token', path.tokenId],
    }),
    getIamTokenQueryKey: ({ path }: { path: { tokenId: string } }) => [
      'admin',
      'iam-token',
      path.tokenId,
    ],
    listCatalogWorkspacesOptions: () => ({
      queryFn: mocks.listWorkspaces,
      queryKey: ['admin', 'access-workspaces'],
    }),
    listIamTokensOptions: () => ({
      queryFn: mocks.listTokens,
      queryKey: ['admin', 'iam-tokens'],
    }),
    listIamTokensQueryKey: () => ['admin', 'iam-tokens'],
    mintIamTokenMutation: () => ({ mutationFn: mocks.mint }),
    patchIamTokenMutation: () => ({ mutationFn: mocks.patch }),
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

describe('AccessAdmin successful token writes', () => {
  const active = token('token-active', 'Active automation')
  const other = token('token-other', 'Other automation')

  beforeEach(async () => {
    vi.clearAllMocks()
    mocks.listTokens.mockResolvedValue([active, other])
    mocks.getToken.mockImplementation(async (tokenId: string) =>
      [active, other].find((candidate) => candidate.principalId === tokenId),
    )
    mocks.listWorkspaces.mockResolvedValue([workspace])
    mocks.listLibraries.mockResolvedValue({ items: [], totalCount: 0 })
    mocks.delete.mockResolvedValue(undefined)
    await i18n.changeLanguage('en')
  })

  it('closes the revoked token without waiting for a paused list refresh', async () => {
    const user = userEvent.setup()
    const client = renderAccess()
    const search = await screen.findByRole('searchbox')
    await user.click(await screen.findByRole('button', { name: active.label }))
    const drawer = await screen.findByRole('dialog', { name: active.label })
    await user.click(await within(drawer).findByRole('button', { name: 'Revoke & delete' }))
    const confirm = await screen.findByRole('dialog', { name: 'Revoke and delete token' })
    // A refresh that started but cannot finish until the network recovers.
    const refresh = vi
      .spyOn(client, 'invalidateQueries')
      .mockReturnValue(new Promise<void>(() => undefined))
    await user.click(within(confirm).getByRole('button', { name: 'Revoke & delete' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(search).toHaveFocus()
    expect(
      client.getQueryData<TokenResponse[]>(['admin', 'iam-tokens'])?.map(({ label }) => label),
    ).toEqual([other.label])
    expect(toast.success).toHaveBeenCalledWith('Token revoked and deleted.')
    expect(refresh).toHaveBeenCalled()
  })

  it('reveals a minted token without waiting for a paused list refresh', async () => {
    const user = userEvent.setup()
    const created = token('token-created', 'CI token')
    mocks.mint.mockResolvedValue({ apiToken: created, token: 'plaintext-token-value' })
    const client = renderAccess()
    await screen.findByRole('searchbox')
    const refresh = vi
      .spyOn(client, 'invalidateQueries')
      .mockReturnValue(new Promise<void>(() => undefined))
    await user.click(screen.getByRole('button', { name: 'Create token' }))
    const form = within(await screen.findByRole('dialog', { name: 'Create token' }))
    await user.type(form.getByRole('textbox', { name: 'Label' }), created.label)
    await user.click(form.getByRole('checkbox', { name: 'Workspace read' }))
    await user.click(form.getByRole('button', { name: 'Create token' }))

    const reveal = await screen.findByRole('dialog', { name: 'Token created' })
    expect(within(reveal).getByText('plaintext-token-value')).toBeInTheDocument()
    expect(
      client.getQueryData<TokenResponse[]>(['admin', 'iam-tokens'])?.map(({ label }) => label),
    ).toEqual([created.label, active.label, other.label])
    expect(refresh).toHaveBeenCalled()
  })

  it('applies an updated token without waiting for a paused detail refresh', async () => {
    const user = userEvent.setup()
    const updated = { ...active, label: 'Renamed token' }
    mocks.patch.mockResolvedValue(updated)
    const client = renderAccess()
    await screen.findByRole('searchbox')
    const refresh = vi
      .spyOn(client, 'invalidateQueries')
      .mockReturnValue(new Promise<void>(() => undefined))
    await user.click(await screen.findByRole('button', { name: active.label }))
    const drawer = await screen.findByRole('dialog', { name: active.label })
    const label = await within(drawer).findByDisplayValue(active.label)
    await user.clear(label)
    await user.type(label, updated.label)
    await user.click(within(drawer).getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(toast.success).toHaveBeenCalledWith('Token updated.'))
    expect(
      client.getQueryData<TokenResponse[]>(['admin', 'iam-tokens'])?.map(({ label }) => label),
    ).toEqual([updated.label, other.label])
    expect(client.getQueryData<TokenResponse>(['admin', 'iam-token', active.principalId])).toEqual(
      updated,
    )
    expect(refresh).toHaveBeenCalled()
  })
})
