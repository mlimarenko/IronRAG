import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createMemoryRouter, RouterProvider } from 'react-router-dom'
import { toast } from 'sonner'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'
import type {
  CatalogLibraryResponse,
  CatalogWorkspaceResponse,
  UserResponse,
} from '@/shared/api/generated'
import type * as UsersApi from './api/users'
import type { UserAccessRevision } from './api/users'
import UsersAdmin from './UsersAdmin'

const ada: UserResponse = {
  authProviderKind: 'local',
  displayName: 'Ada Lovelace',
  email: 'ada@example.com',
  login: 'ada',
  principalId: 'user-self',
  role: 'admin',
}

const grace: UserResponse = {
  authProviderKind: 'local',
  displayName: 'Grace Hopper',
  email: 'grace@example.com',
  login: 'grace',
  principalId: 'user-grace',
  role: 'operator',
}

const sso: UserResponse = {
  authProviderKind: 'oidc:6f1c2d3e',
  displayName: 'Mary Jackson',
  email: 'mary@example.com',
  login: 'oidc-0b7f4d2a9c1e8f3a5b6d7c8e9f0a1b2c3d4e5f60718293a4b5c6d7e8f9a0b1c2',
  principalId: 'user-sso',
  role: 'viewer',
}

const workspace: CatalogWorkspaceResponse = {
  displayName: 'Workspace One',
  id: 'workspace-1',
  lifecycleState: 'active',
  slug: 'workspace-one',
}

const library = {
  displayName: 'Library One',
  id: 'library-1',
  slug: 'library-one',
  workspaceId: workspace.id,
} as CatalogLibraryResponse

const accessRevision: UserAccessRevision = {
  access: {
    libraries: [
      {
        displayName: library.displayName,
        grantId: 'grant-library-1',
        libraryId: library.id,
        permissionKind: 'library_read',
        workspaceId: workspace.id,
      },
    ],
    principalId: grace.principalId,
    workspaces: [
      {
        displayName: workspace.displayName,
        grantId: 'grant-workspace-1',
        permissionKind: 'workspace_read',
        workspaceId: workspace.id,
      },
    ],
  },
  etag: '"etag-1"',
}

const mocks = vi.hoisted(() => {
  const state: {
    revision?: UserAccessRevision
    accessState: 'loading' | 'error' | 'ready'
    rolePending: boolean
    librariesIncomplete: boolean
    users: UserResponse[]
  } = {
    accessState: 'ready',
    rolePending: false,
    librariesIncomplete: false,
    users: [],
  }
  return {
    ...state,
    createUser: vi.fn(),
    deleteUser: vi.fn(),
    listCatalogLibraries: vi.fn(),
    listUsers: vi.fn(),
    listWorkspaces: vi.fn(),
    patchUser: vi.fn(),
    setUserAccess: vi.fn(),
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
    locale: 'en',
    user: { id: 'user-self' },
  }),
}))

vi.mock('@/shared/api', () => ({
  Catalog: {
    listCatalogLibraries: mocks.listCatalogLibraries,
  },
  queries: {
    listCatalogWorkspacesOptions: () => ({
      queryFn: mocks.listWorkspaces,
      queryKey: ['admin', 'catalog-workspaces'],
    }),
    listIamUsersOptions: () => ({
      queryFn: mocks.listUsers,
      queryKey: ['admin', 'iam-users'],
    }),
  },
}))

vi.mock('./api/users', async (importOriginal) => {
  const actual = await importOriginal<typeof UsersApi>()
  return {
    ...actual,
    useUserMutations: () => ({
      createUser: { isPending: false, mutate: mocks.createUser },
      deleteUser: { isPending: false, mutate: mocks.deleteUser },
      patchUser: { isPending: mocks.rolePending, mutate: mocks.patchUser },
      setUserAccess: { isPending: false, mutate: mocks.setUserAccess },
    }),
    userAccessOptions: (userId: string) => ({
      queryFn: async () => {
        if (mocks.accessState === 'loading') return await new Promise(() => undefined)
        if (mocks.accessState === 'error') throw new Error('access failed')
        return mocks.revision ?? accessRevision
      },
      queryKey: ['admin', 'user-access', userId],
    }),
  }
})

function renderUsers() {
  const queryClient = new QueryClient({
    defaultOptions: { mutations: { retry: false }, queries: { retry: false } },
  })
  const router = createMemoryRouter([{ element: <UsersAdmin />, path: '/admin/users' }], {
    initialEntries: ['/admin/users'],
  })
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  )
  return queryClient
}

async function openAccess(user: ReturnType<typeof userEvent.setup>) {
  await screen.findByText(grace.displayName)
  const row = screen.getByText(grace.displayName).closest('article')
  if (!row) throw new Error('Grace Hopper row did not render')
  await user.click(within(row).getByRole('button', { name: `Manage access: ${grace.login}` }))
  return screen.findByRole('dialog', { name: `Access: ${grace.login}` })
}

async function fillCreateForm(user: ReturnType<typeof userEvent.setup>, dialog: HTMLElement) {
  const form = within(dialog)
  await user.type(form.getByRole('textbox', { name: 'Login' }), 'new.user')
  await user.type(form.getByRole('textbox', { name: 'Email' }), 'new@example.com')
  await user.type(form.getByRole('textbox', { name: 'Display name' }), 'New User')
  await user.type(form.getByLabelText(/^Password/), 'password1')
}

describe('UsersAdmin', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    delete mocks.revision
    mocks.accessState = 'ready'
    mocks.rolePending = false
    mocks.librariesIncomplete = false
    mocks.users = [ada, grace]
    mocks.listUsers.mockImplementation(async () => mocks.users)
    mocks.listWorkspaces.mockResolvedValue([workspace])
    mocks.listCatalogLibraries.mockImplementation(
      async ({ query }: { query: { offset: number } }) => {
        if (mocks.librariesIncomplete) {
          if (query.offset === 0) {
            return {
              data: { items: [library], limit: 200, offset: 0, totalCount: 3 },
            }
          }
          return {
            data: { items: [], limit: 200, offset: query.offset, totalCount: 3 },
          }
        }
        return {
          data: { items: [library], limit: 200, offset: 0, totalCount: 1 },
        }
      },
    )
    mocks.createUser.mockImplementation((_variables, options) => {
      options?.onSuccess?.({ login: _variables.body.login })
    })
    mocks.patchUser.mockImplementation((_variables, options) => {
      options?.onSuccess?.(undefined)
    })
    mocks.deleteUser.mockImplementation((_variables, options) => {
      options?.onSuccess?.(undefined)
    })
    mocks.setUserAccess.mockImplementation((_variables, options) => {
      options?.onSuccess?.(undefined)
    })
    await i18n.changeLanguage('en')
  })

  it('shows the loading state while users are fetched', async () => {
    mocks.listUsers.mockImplementation(() => new Promise(() => undefined))
    renderUsers()

    expect(await screen.findByText('Loading')).toBeInTheDocument()
    expect(screen.queryByText(ada.displayName)).not.toBeInTheDocument()
  })

  it('retries after a users list failure', async () => {
    const user = userEvent.setup()
    mocks.listUsers.mockRejectedValueOnce(new Error('users failed'))
    renderUsers()

    expect(await screen.findByText('Failed to load users')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Try again' }))

    expect(await screen.findByText(ada.displayName)).toBeInTheDocument()
    expect(mocks.listUsers).toHaveBeenCalledTimes(2)
  })

  it('shows the empty directory when no users exist', async () => {
    mocks.users = []
    renderUsers()

    expect(await screen.findByText('No users yet')).toBeInTheDocument()
  })

  it('lists users with self badge and initials', async () => {
    renderUsers()

    expect(await screen.findByText(ada.displayName)).toBeInTheDocument()
    expect(screen.getByText('This is you')).toBeInTheDocument()
    expect(screen.getByText('AL')).toBeInTheDocument()
    expect(screen.getByText(grace.displayName)).toBeInTheDocument()
    expect(screen.getByText('GH')).toBeInTheDocument()
    expect(screen.getByText(`${ada.login} · ${ada.email}`)).toBeInTheDocument()
  })

  it('shows the email instead of the internal OIDC login in the directory', async () => {
    mocks.users = [sso]
    renderUsers()

    expect(await screen.findByText(sso.displayName)).toBeInTheDocument()
    expect(screen.getByText(sso.email)).toBeInTheDocument()
    expect(screen.queryByText(new RegExp(sso.login))).not.toBeInTheDocument()
    expect(screen.queryByText(/oidc-/)).not.toBeInTheDocument()
  })

  it('omits repeated account details while retaining a distinct local login', async () => {
    mocks.users = [
      { ...sso, displayName: sso.email },
      { ...ada, displayName: ada.email.toUpperCase() },
    ]
    renderUsers()

    const external = await screen.findByRole('article', { name: sso.email })
    expect(within(external).getAllByText(sso.email)).toHaveLength(1)
    const local = screen.getByRole('article', { name: `${ada.email.toUpperCase()} · ${ada.login}` })
    expect(within(local).getByText(ada.login)).toBeInTheDocument()
    expect(within(local).queryByText(ada.email)).not.toBeInTheDocument()
  })

  it('identifies an SSO user by email for role changes and confirmed removal', async () => {
    const user = userEvent.setup()
    mocks.users = [sso]
    renderUsers()
    const row = await screen.findByRole('article')
    await chooseOption(user, within(row).getByRole('combobox'), 'Operator')
    expect(toast.success).toHaveBeenCalledWith(`Role updated for ${sso.email}`)
    await user.click(within(row).getByRole('button', { name: `Delete: ${sso.email}` }))
    const dialog = await screen.findByRole('dialog', { name: 'Delete user' })
    expect(dialog).toHaveTextContent(sso.email)
    expect(dialog).not.toHaveTextContent(sso.login)
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }))
    expect(mocks.deleteUser).toHaveBeenCalledWith(
      { path: { userId: sso.principalId } },
      expect.anything(),
    )
    expect(toast.success).toHaveBeenCalledWith(`User ${sso.email} deleted.`)
  })

  it('distinguishes accounts with the same name and refuses a different account’s grants', async () => {
    const user = userEvent.setup()
    mocks.users = [grace, { ...sso, displayName: grace.displayName }]
    renderUsers()
    const row = await screen.findByRole('article', { name: `${grace.displayName} · ${sso.email}` })
    expect(within(row).getByRole('group', { name: sso.email })).toBeVisible()
    for (const handle of [sso.email, grace.login]) {
      expect(screen.getByRole('combobox', { name: `Change role: ${handle}` })).toBeEnabled()
      expect(screen.getByRole('button', { name: `Delete: ${handle}` })).toBeEnabled()
    }
    await user.click(screen.getByRole('button', { name: `Manage access: ${sso.email}` }))
    const dialog = within(await screen.findByRole('dialog', { name: `Access: ${sso.email}` }))
    const retry = await dialog.findByRole('button', { name: 'Try again' })
    expect(dialog.queryByRole('combobox')).toBeNull()
    expect(dialog.getByRole('button', { name: 'Save' })).toBeDisabled()
    mocks.revision = {
      ...accessRevision,
      access: { ...accessRevision.access, principalId: sso.principalId },
    }
    await user.click(retry)
    expect(await dialog.findByRole('combobox')).toHaveTextContent('Read')
    expect(mocks.setUserAccess).not.toHaveBeenCalled()
  })

  it('locks role and delete controls on the current account', async () => {
    renderUsers()
    const row = (await screen.findByText(ada.displayName)).closest('article')
    if (!row) throw new Error('Ada Lovelace row did not render')

    const role = within(row).getByRole('combobox', { name: `Change role: ${ada.login}` })
    const remove = within(row).getByRole('button', { name: `Delete: ${ada.login}` })
    expect(role).toBeDisabled()
    expect(remove).toBeDisabled()
    const description = within(row).getByText(
      'You cannot change your own role or delete your account.',
    )
    expect(description).toHaveClass('field-hint')
    expect(description).toBeVisible()
    expect(role).toHaveAttribute('aria-describedby', description.id)
    expect(remove).toHaveAttribute('aria-describedby', description.id)
    expect(role).not.toHaveAttribute('title')
    expect(remove).not.toHaveAttribute('title')
  })

  it('shows no matches when the role filter has no users', async () => {
    const user = userEvent.setup()
    renderUsers()
    await screen.findByText(grace.displayName)

    await chooseOption(user, screen.getByRole('combobox', { name: 'Role' }), 'Viewer')

    expect(await screen.findByText('No matches')).toBeInTheDocument()
    expect(screen.queryByText(grace.displayName)).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Clear filters' }))
    expect(screen.getByText(grace.displayName)).toBeInTheDocument()
    expect(screen.getByRole('searchbox')).toHaveFocus()
  })

  it('filters the list by a search for grace', async () => {
    const user = userEvent.setup()
    renderUsers()
    await screen.findByText(ada.displayName)

    await user.type(screen.getByRole('searchbox', { name: 'Name, login, email' }), 'grace')

    expect(screen.getByText(grace.displayName)).toBeInTheDocument()
    expect(screen.queryByText(ada.displayName)).not.toBeInTheDocument()
  })

  it('keeps focus and ignores pointer and typeahead input during a role update', async () => {
    const user = userEvent.setup()
    mocks.rolePending = true
    const client = renderUsers()
    const role = await screen.findByRole('combobox', { name: `Change role: ${grace.login}` })
    role.focus()
    await user.click(role)
    await user.keyboard('{ArrowDown}{Enter}x')
    expect(role).toHaveFocus()
    expect(screen.queryByRole('listbox')).toBeNull()
    expect(mocks.patchUser).not.toHaveBeenCalled()
    mocks.rolePending = false
    await act(() =>
      client.setQueryData(['admin', 'iam-users'], [ada, { ...grace, role: 'viewer' }]),
    )
    await waitFor(() => expect(role).not.toHaveAttribute('aria-disabled', 'true'))
    expect(role).toHaveFocus()
    await user.keyboard('o')
    expect(mocks.patchUser).toHaveBeenCalledTimes(1)
    expect(mocks.patchUser.mock.calls[0]?.[0]).toEqual({
      body: { role: 'operator' },
      path: { userId: grace.principalId },
    })
  })

  it('changes another user role and toasts success', async () => {
    const user = userEvent.setup()
    renderUsers()
    const row = (await screen.findByText(grace.displayName)).closest('article')
    if (!row) throw new Error('Grace Hopper row did not render')

    await chooseOption(
      user,
      within(row).getByRole('combobox', { name: `Change role: ${grace.login}` }),
      'Admin',
    )

    expect(mocks.patchUser).toHaveBeenCalledWith(
      { body: { role: 'admin' }, path: { userId: grace.principalId } },
      expect.objectContaining({ onSuccess: expect.any(Function), onError: expect.any(Function) }),
    )
    expect(toast.success).toHaveBeenCalledWith('Role updated for grace')
  })

  it('explains a 409 when changing role would remove the last admin', async () => {
    const user = userEvent.setup()
    mocks.patchUser.mockImplementation((_variables, options) => {
      options?.onError?.({ status: 409 })
    })
    renderUsers()
    const row = (await screen.findByText(grace.displayName)).closest('article')
    if (!row) throw new Error('Grace Hopper row did not render')

    await chooseOption(
      user,
      within(row).getByRole('combobox', { name: `Change role: ${grace.login}` }),
      'Admin',
    )

    expect(toast.error).toHaveBeenCalledWith('The final administrator cannot be removed.')
  })

  it('explains a failed role change that is not a 409', async () => {
    const user = userEvent.setup()
    mocks.patchUser.mockImplementation((_variables, options) => {
      options?.onError?.(new Error('role backend failed'))
    })
    renderUsers()
    const row = (await screen.findByText(grace.displayName)).closest('article')
    if (!row) throw new Error('Grace Hopper row did not render')

    await chooseOption(
      user,
      within(row).getByRole('combobox', { name: `Change role: ${grace.login}` }),
      'Viewer',
    )

    expect(toast.error).toHaveBeenCalledWith('role backend failed')
  })

  it('validates the create dialog and keeps Create disabled', async () => {
    const user = userEvent.setup()
    renderUsers()
    await user.click(await screen.findByRole('button', { name: 'Create' }))
    const dialog = screen.getByRole('dialog', { name: 'Create user' })

    const login = within(dialog).getByRole('textbox', { name: 'Login' })
    await user.type(login, 'Ada')
    expect(login).toHaveAccessibleDescription(/lowercase letters, numbers/)
    const email = within(dialog).getByRole('textbox', { name: 'Email' })
    await user.type(email, 'incomplete@')
    expect(email).toHaveAccessibleDescription('Enter a valid email address')
    expect(within(dialog).getByLabelText(/^Password/)).toHaveAccessibleDescription(
      /at least 8 characters/,
    )
    expect(within(dialog).getByRole('button', { name: 'Create' })).toBeDisabled()
    expect(mocks.createUser).not.toHaveBeenCalled()
  })

  it('creates a user after the form is valid', async () => {
    const user = userEvent.setup()
    renderUsers()
    await user.click(await screen.findByRole('button', { name: 'Create' }))
    const dialog = screen.getByRole('dialog', { name: 'Create user' })
    await fillCreateForm(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: 'Create' }))

    expect(mocks.createUser).toHaveBeenCalledWith(
      {
        body: {
          displayName: 'New User',
          email: 'new@example.com',
          login: 'new.user',
          password: 'password1',
          role: 'viewer',
        },
      },
      expect.objectContaining({ onSuccess: expect.any(Function), onError: expect.any(Function) }),
    )
    expect(toast.success).toHaveBeenCalledWith('User new.user created')
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Create user' })).not.toBeInTheDocument()
    })
  })

  it('keeps the create dialog open after a failed save', async () => {
    const user = userEvent.setup()
    mocks.createUser.mockImplementation((_variables, options) => {
      options?.onError?.(new Error('create backend failed'))
    })
    renderUsers()
    await user.click(await screen.findByRole('button', { name: 'Create' }))
    const dialog = screen.getByRole('dialog', { name: 'Create user' })
    await fillCreateForm(user, dialog)
    await user.click(within(dialog).getByRole('button', { name: 'Create' }))

    expect(toast.error).toHaveBeenCalledWith('create backend failed')
    expect(screen.getByRole('dialog', { name: 'Create user' })).toBeInTheDocument()
  })

  it('closes the create dialog without mutating when cancelled', async () => {
    const user = userEvent.setup()
    renderUsers()
    await user.click(await screen.findByRole('button', { name: 'Create' }))
    const dialog = screen.getByRole('dialog', { name: 'Create user' })
    await user.type(within(dialog).getByRole('textbox', { name: 'Login' }), 'draft')
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Create user' })).not.toBeInTheDocument()
    })
    expect(mocks.createUser).not.toHaveBeenCalled()
  })

  it('deletes another user after confirmation', async () => {
    const user = userEvent.setup()
    const client = renderUsers()
    mocks.deleteUser.mockImplementationOnce((_variables, options) => {
      client.setQueryData(['admin', 'iam-users'], [ada])
      options.onSuccess()
    })
    const row = (await screen.findByText(grace.displayName)).closest('article')
    if (!row) throw new Error('Grace Hopper row did not render')
    await user.click(within(row).getByRole('button', { name: `Delete: ${grace.login}` }))
    const dialog = await screen.findByRole('dialog', { name: 'Delete user' })
    expect(dialog).toHaveAccessibleDescription(/grace will lose all permissions.*sessions will end/)

    await user.click(within(dialog).getByRole('button', { name: 'Delete' }))

    expect(mocks.deleteUser).toHaveBeenCalledWith(
      { path: { userId: grace.principalId } },
      expect.objectContaining({ onSuccess: expect.any(Function), onError: expect.any(Function) }),
    )
    expect(toast.success).toHaveBeenCalledWith('User grace deleted.')
    await waitFor(() => expect(screen.getByRole('searchbox')).toHaveFocus())
  })

  it('explains a 409 when deleting the last administrator', async () => {
    const user = userEvent.setup()
    mocks.deleteUser.mockImplementation((_variables, options) => {
      options?.onError?.({ status: 409 })
    })
    renderUsers()
    const row = (await screen.findByText(grace.displayName)).closest('article')
    if (!row) throw new Error('Grace Hopper row did not render')
    await user.click(within(row).getByRole('button', { name: `Delete: ${grace.login}` }))
    const dialog = await screen.findByRole('dialog', { name: 'Delete user' })
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }))

    expect(toast.error).toHaveBeenCalledWith('The final administrator cannot be removed.')
    expect(screen.getByRole('dialog', { name: 'Delete user' })).toBeInTheDocument()
  })

  it('shows access loading inside the manage-access dialog', async () => {
    const user = userEvent.setup()
    mocks.accessState = 'loading'
    renderUsers()
    const dialog = await openAccess(user)

    expect(await within(dialog).findByText('Loading access...')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
  })

  it('retries when access loading fails', async () => {
    const user = userEvent.setup()
    mocks.accessState = 'error'
    renderUsers()
    const dialog = await openAccess(user)

    expect(await within(dialog).findByText('Failed to load access')).toBeInTheDocument()
    mocks.accessState = 'ready'
    await user.click(within(dialog).getByRole('button', { name: 'Try again' }))
    expect(await within(dialog).findByText(workspace.displayName)).toBeInTheDocument()
  })

  it('only enables saving while a permission differs from the original', async () => {
    const user = userEvent.setup()
    renderUsers()
    const dialog = await openAccess(user)

    expect(await within(dialog).findByText(workspace.displayName)).toBeInTheDocument()
    expect(within(dialog).getByRole('searchbox', { name: 'Resource name' })).toBeInTheDocument()
    const save = within(dialog).getByRole('button', { name: 'Save' })
    const permission = within(dialog).getByRole('combobox', { name: 'Permission: Workspace One' })
    expect(save).toBeDisabled()
    await chooseOption(user, permission, 'Admin')
    expect(save).toBeEnabled()
    await chooseOption(user, permission, 'Read')
    expect(save).toBeDisabled()
  })

  it('expands a workspace to show its libraries', async () => {
    const user = userEvent.setup()
    renderUsers()
    const dialog = await openAccess(user)
    await within(dialog).findByText(workspace.displayName)

    expect(within(dialog).queryByText(library.displayName)).not.toBeInTheDocument()
    const toggle = within(dialog).getByRole('button', { name: workspace.displayName })
    expect(toggle).toHaveAccessibleDescription('Libraries: 1')
    await user.click(toggle)
    expect(within(dialog).getByText(library.displayName)).toBeInTheDocument()
  })

  it('filters libraries without changing the saved disclosure or the workspace scope', async () => {
    const user = userEvent.setup()
    const other = { ...library, id: 'library-2', displayName: 'Library Two' }
    mocks.listCatalogLibraries.mockResolvedValueOnce({
      data: { items: [library, other], limit: 200, offset: 0, totalCount: 2 },
    })
    renderUsers()
    const dialog = within(await openAccess(user))
    const toggle = await dialog.findByRole('button', { name: workspace.displayName })
    const search = dialog.getByRole('searchbox', { name: 'Resource name' })
    await user.type(search, 'library one')
    expect(toggle).toHaveAccessibleName(workspace.displayName)
    expect(toggle).toHaveAccessibleDescription('Matching libraries: 1 of 2')
    expect(dialog.getByText(library.displayName)).toBeVisible()
    expect(dialog.queryByText(other.displayName)).toBeNull()
    await user.clear(search)
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    await user.click(toggle)
    await user.type(search, 'workspace')
    expect(toggle).toHaveAttribute('aria-expanded', 'false')
    expect(dialog.queryByText(library.displayName)).toBeNull()
    await user.click(toggle)
    expect(dialog.getByText(other.displayName)).toBeVisible()
    await user.click(toggle)
    await user.clear(search)
    expect(toggle).toHaveAttribute('aria-expanded', 'true')
    expect(toggle).toHaveAccessibleDescription('Libraries: 2')
    expect(dialog.getByText(other.displayName)).toBeVisible()
    expect(mocks.setUserAccess).not.toHaveBeenCalled()
  })

  it('does not show an unusable filter or a no-match message for an empty catalog', async () => {
    mocks.listWorkspaces.mockResolvedValueOnce([])
    const user = userEvent.setup()
    renderUsers()
    const dialog = within(await openAccess(user))
    expect(await dialog.findByText('No workspace')).toBeVisible()
    expect(dialog.queryByRole('searchbox')).toBeNull()
    expect(dialog.queryByText('No matches')).toBeNull()
    expect(dialog.getByRole('button', { name: 'Save' })).toBeDisabled()
  })

  it.each(['workspace_read', 'workspace_admin', 'query_run'] as const)(
    'retains hidden %s and edited library grants when saving a filtered list',
    async (permission) => {
      const user = userEvent.setup()
      if (permission === 'query_run') {
        mocks.revision = {
          ...accessRevision,
          access: {
            ...accessRevision.access,
            workspaces: [{ ...accessRevision.access.workspaces[0]!, permissionKind: permission }],
          },
        }
      }
      renderUsers()
      const dialog = await openAccess(user)
      await within(dialog).findByText(workspace.displayName)
      if (permission === 'workspace_admin') {
        await chooseOption(user, within(dialog).getByRole('combobox'), 'Admin')
      } else if (permission === 'query_run') {
        const current = within(dialog).getByRole('combobox')
        expect(current).toHaveTextContent('Queries and assistant')
        await user.click(current)
        await user.keyboard('{Enter}')
        expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
      }
      await user.click(within(dialog).getByRole('button', { name: /Workspace One/ }))
      await chooseOption(
        user,
        within(dialog).getByRole('combobox', { name: 'Permission: Workspace One / Library One' }),
        'Write and import',
      )
      await user.type(within(dialog).getByRole('searchbox'), 'no such resource')
      expect(within(dialog).getByText('No matches')).toBeInTheDocument()
      await user.click(within(dialog).getByRole('button', { name: 'Save' }))

      expect(mocks.setUserAccess).toHaveBeenCalledWith(
        {
          body: {
            libraries: [{ libraryId: library.id, permissionKind: 'library_write' }],
            workspaces: [{ permissionKind: permission, workspaceId: workspace.id }],
          },
          etag: '"etag-1"',
          userId: grace.principalId,
        },
        expect.objectContaining({ onSuccess: expect.any(Function), onError: expect.any(Function) }),
      )
      expect(toast.success).toHaveBeenCalledWith(`Access updated for ${grace.login}`)
    },
  )

  it('preserves every existing grant when another row changes, including hidden resources', async () => {
    const user = userEvent.setup()
    const existing = accessRevision.access.workspaces[0]!
    const hidden = { ...existing, workspaceId: 'hidden', displayName: 'Hidden' }
    mocks.revision = {
      ...accessRevision,
      access: {
        ...accessRevision.access,
        workspaces: [
          existing,
          { ...existing, grantId: 'query', permissionKind: 'query_run' },
          { ...hidden, grantId: 'hidden-read' },
          { ...hidden, grantId: 'hidden-audit', permissionKind: 'audit_read' },
        ],
      },
    }
    renderUsers()
    const dialog = within(await openAccess(user))
    const control = await dialog.findByRole('combobox', { name: 'Permission: Workspace One' })
    const current = 'Workspace read, Queries and assistant'
    expect(control).toHaveTextContent(current)
    await chooseOption(user, control, 'No access')
    await chooseOption(user, control, current)
    expect(dialog.getByRole('button', { name: 'Save' })).toBeDisabled()
    await user.click(dialog.getByRole('button', { name: workspace.displayName }))
    const libraryControl = dialog.getByRole('combobox', { name: /Library One/ })
    await user.click(libraryControl)
    expect(screen.queryByRole('option', { name: /Queries/ })).toBeNull()
    await user.click(screen.getByRole('option', { name: 'Write and import' }))
    await user.click(dialog.getByRole('button', { name: 'Save' }))
    expect(mocks.setUserAccess.mock.calls[0]?.[0]).toEqual({
      userId: grace.principalId,
      etag: accessRevision.etag,
      body: {
        workspaces: mocks.revision.access.workspaces.map(({ workspaceId, permissionKind }) => ({
          workspaceId,
          permissionKind,
        })),
        libraries: [{ libraryId: library.id, permissionKind: 'library_write' }],
      },
    })
  })

  it('requires a revision before editing and lets the administrator retry a missing one', async () => {
    const user = userEvent.setup()
    mocks.revision = { ...accessRevision, etag: null }
    renderUsers()
    const dialog = within(await openAccess(user))
    const retry = await dialog.findByRole('button', { name: 'Try again' })
    expect(dialog.queryByRole('combobox')).toBeNull()
    expect(dialog.getByRole('button', { name: 'Save' })).toBeDisabled()
    mocks.revision = accessRevision
    await user.click(retry)
    expect(await dialog.findByRole('combobox')).toHaveTextContent('Read')
    expect(mocks.setUserAccess).not.toHaveBeenCalled()
  })

  it('requires a reload after a revision change even if the original grants return', async () => {
    const user = userEvent.setup()
    const client = renderUsers()
    const dialog = within(await openAccess(user))
    const control = await dialog.findByRole('combobox')
    const save = dialog.getByRole('button', { name: 'Save' })
    await chooseOption(user, control, 'Admin')
    expect(save).toBeEnabled()
    await user.click(dialog.getByRole('button', { name: workspace.displayName }))
    const libraryControl = dialog.getByRole('combobox', { name: /Library One/ })
    mocks.revision = { access: { ...accessRevision.access, libraries: [] }, etag: '"etag-2"' }
    await act(() => client.invalidateQueries({ queryKey: ['admin', 'user-access'] }))
    await dialog.findByText(/Access changed elsewhere/)
    expect(libraryControl).toHaveTextContent('No access')
    expect(save).toBeDisabled()
    mocks.revision = accessRevision
    await act(() => client.invalidateQueries({ queryKey: ['admin', 'user-access'] }))
    await waitFor(() => expect(libraryControl).toHaveTextContent('Read and export'))
    expect(dialog.getByText(/Access changed elsewhere/)).toBeVisible()
    expect(save).toBeDisabled()
    expect(control).toBeDisabled()
    await user.click(dialog.getByRole('button', { name: 'Reload access' }))
    await waitFor(() => expect(control).toBeEnabled())
    expect(control).toHaveTextContent('Read')
    expect(save).toBeDisabled()
    expect(mocks.setUserAccess).not.toHaveBeenCalled()
  })

  it('reloads a stale access revision after a 409', async () => {
    const user = userEvent.setup()
    mocks.setUserAccess.mockImplementation((_variables, options) => {
      options?.onError?.({ status: 409 })
    })
    renderUsers()
    const dialog = await openAccess(user)
    await within(dialog).findByText(workspace.displayName)
    await chooseOption(user, within(dialog).getByRole('combobox'), 'No access')
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))

    expect(await within(dialog).findByText(/Access changed elsewhere/)).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    await user.click(within(dialog).getByRole('button', { name: 'Reload access' }))
    expect(within(dialog).queryByText(/Access changed elsewhere/)).not.toBeInTheDocument()
    expect(within(dialog).getByRole('combobox')).toHaveTextContent('Read')
  })

  it('keeps edits but blocks saving until the incomplete library list is reloaded', async () => {
    const user = userEvent.setup()
    mocks.librariesIncomplete = true
    renderUsers()
    const dialog = await openAccess(user)

    expect(
      await within(dialog).findByText(/complete library list could not be loaded/),
    ).toBeInTheDocument()
    await chooseOption(user, within(dialog).getByRole('combobox'), 'Admin')
    expect(
      within(dialog).getByRole('button', { name: workspace.displayName }),
    ).not.toHaveAccessibleDescription()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    mocks.librariesIncomplete = false
    await user.click(within(dialog).getByRole('button', { name: 'Try again' }))
    await waitFor(() => expect(within(dialog).getByRole('button', { name: 'Save' })).toBeEnabled())
    expect(within(dialog).getByRole('combobox')).toHaveTextContent('Admin')
    expect(within(dialog).queryByRole('alert')).toBeNull()
    expect(mocks.setUserAccess).not.toHaveBeenCalled()
  })

  it('discards only unavailable edits after a complete catalog refresh, not filtered or existing grants', async () => {
    const user = userEvent.setup()
    const removed = { ...library, id: 'removed', displayName: 'Temporary library' }
    mocks.listCatalogLibraries
      .mockResolvedValueOnce({ data: { items: [library, removed], totalCount: 3 } })
      .mockResolvedValueOnce({ data: { items: [], totalCount: 3 } })
    renderUsers()
    const dialog = within(await openAccess(user))
    await user.click(await dialog.findByRole('button', { name: workspace.displayName }))
    await chooseOption(
      user,
      dialog.getByRole('combobox', { name: /Temporary library/ }),
      'Write and import',
    )
    await chooseOption(
      user,
      dialog.getByRole('combobox', { name: 'Permission: Workspace One' }),
      'Admin',
    )
    const search = dialog.getByRole('searchbox')
    await user.type(search, 'no match')
    await user.click(dialog.getByRole('button', { name: 'Try again' }))
    const discard = await dialog.findByRole('button', {
      name: 'Discard changes for missing resources',
    })
    const save = dialog.getByRole('button', { name: 'Save' })
    expect(save).toBeDisabled()
    await user.click(discard)
    expect(search).toHaveFocus()
    expect(save).toBeEnabled()
    await user.click(save)
    expect(mocks.setUserAccess.mock.calls[0]?.[0]).toEqual({
      etag: accessRevision.etag,
      userId: grace.principalId,
      body: {
        workspaces: [{ workspaceId: workspace.id, permissionKind: 'workspace_admin' }],
        libraries: [{ libraryId: library.id, permissionKind: 'library_read' }],
      },
    })
  })

  it('closes the access dialog from Cancel', async () => {
    const user = userEvent.setup()
    renderUsers()
    const dialog = await openAccess(user)
    await within(dialog).findByText(workspace.displayName)
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    await waitFor(() => {
      expect(
        screen.queryByRole('dialog', { name: `Access: ${grace.login}` }),
      ).not.toBeInTheDocument()
    })
    expect(mocks.setUserAccess).not.toHaveBeenCalled()
  })
})
