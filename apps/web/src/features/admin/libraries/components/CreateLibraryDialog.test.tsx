import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { ApiError } from '@/shared/api/runtime'
import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'
import type { CreateLibraryInput } from '@/features/admin/libraries/api/useLibrariesAdmin'
import { CreateLibraryDialog } from './CreateLibraryDialog'

const mocks = vi.hoisted(() => ({
  state: { isError: false, isLoading: false },
  workspaces: [
    { displayName: 'Workspace One', id: 'workspace-1', lifecycleState: 'active', slug: 'w1' },
    { displayName: 'Workspace Two', id: 'workspace-2', lifecycleState: 'active', slug: 'w2' },
  ],
}))

vi.mock('@/features/admin/libraries/api/useLibrariesAdmin', () => ({
  useLibraryWorkspaces: () => ({
    data: mocks.state.isError ? undefined : mocks.workspaces,
    isError: mocks.state.isError,
    isLoading: mocks.state.isLoading,
  }),
}))

function renderDialog({
  defaultWorkspaceId = null as string | null,
  onCreate = vi.fn(async () => undefined),
}: {
  defaultWorkspaceId?: string | null
  onCreate?: (input: CreateLibraryInput) => Promise<void>
} = {}) {
  const onOpenChange = vi.fn()
  render(
    <CreateLibraryDialog
      open
      onOpenChange={onOpenChange}
      defaultWorkspaceId={defaultWorkspaceId}
      onCreate={onCreate}
    />,
  )
  return { onCreate, onOpenChange }
}

function field(dialog: HTMLElement, role: 'combobox' | 'textbox', name: RegExp) {
  return within(dialog).getByRole(role, { name })
}

describe('CreateLibraryDialog', () => {
  beforeEach(async () => {
    mocks.state.isError = false
    mocks.state.isLoading = false
    await i18n.changeLanguage('en')
  })

  it('preselects the active workspace, then submits the changed one with a trimmed name', async () => {
    const user = userEvent.setup()
    const { onCreate, onOpenChange } = renderDialog({ defaultWorkspaceId: 'workspace-2' })
    const dialog = screen.getByRole('dialog', { name: 'Create library' })
    const workspaceSelect = field(dialog, 'combobox', /Workspace/)

    expect(workspaceSelect).toHaveTextContent('Workspace Two')
    await chooseOption(user, workspaceSelect, 'Workspace One')
    await user.type(field(dialog, 'textbox', /Library name/), '  Research  ')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))

    await waitFor(() => {
      expect(onCreate).toHaveBeenCalledWith({ name: 'Research', workspaceId: 'workspace-1' })
    })
    expect(onCreate).toHaveBeenCalledTimes(1)
    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it('rejects an empty or whitespace-only name with an associated error', async () => {
    const user = userEvent.setup()
    const { onCreate } = renderDialog({ defaultWorkspaceId: 'workspace-1' })
    const dialog = screen.getByRole('dialog', { name: 'Create library' })
    const name = field(dialog, 'textbox', /Library name/)

    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))
    expect(name).toHaveAttribute('aria-invalid', 'true')
    expect(name).toHaveAccessibleDescription('Enter a library name.')
    expect(onCreate).not.toHaveBeenCalled()

    await user.type(name, '   ')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))
    expect(onCreate).not.toHaveBeenCalled()
  })

  it('retains the draft and shows an accessible create error', async () => {
    const user = userEvent.setup()
    const { onCreate, onOpenChange } = renderDialog({
      defaultWorkspaceId: 'workspace-1',
      onCreate: vi.fn().mockRejectedValue(new ApiError(403, { detail: 'Internal policy name' })),
    })
    const dialog = screen.getByRole('dialog', { name: 'Create library' })
    const name = field(dialog, 'textbox', /Library name/)
    await user.type(name, 'Handbook')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))

    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'You do not have permission to create a library in this workspace.',
    )
    expect(within(dialog).queryByText('Internal policy name')).not.toBeInTheDocument()
    expect(name).toHaveValue('Handbook')
    expect(field(dialog, 'combobox', /Workspace/)).toHaveTextContent('Workspace One')
    expect(onCreate).toHaveBeenCalledTimes(1)
    expect(onOpenChange).not.toHaveBeenCalledWith(false)
  })

  it('reports the workspace 401 denial as a permission error without resubmitting', async () => {
    const user = userEvent.setup()
    const { onCreate, onOpenChange } = renderDialog({
      defaultWorkspaceId: 'workspace-1',
      onCreate: vi.fn().mockRejectedValue(new ApiError(401, { detail: 'workspace denied' })),
    })
    const dialog = screen.getByRole('dialog', { name: 'Create library' })
    const name = field(dialog, 'textbox', /Library name/)
    await user.type(name, 'Handbook')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))

    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'You do not have permission to create a library in this workspace.',
    )
    expect(name).toHaveValue('Handbook')
    expect(onCreate).toHaveBeenCalledTimes(1)
    await waitFor(() => expect(onOpenChange).not.toHaveBeenCalledWith(false))
  })

  it('lets the person dismiss the dialog after a settled transport failure', async () => {
    const user = userEvent.setup()
    const { onCreate, onOpenChange } = renderDialog({
      defaultWorkspaceId: 'workspace-1',
      onCreate: vi.fn().mockRejectedValue(new TypeError('Failed to fetch')),
    })
    const dialog = screen.getByRole('dialog', { name: 'Create library' })
    await user.type(field(dialog, 'textbox', /Library name/), 'Handbook')
    await user.click(within(dialog).getByRole('button', { name: 'Create library' }))
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Could not confirm creation. Check the library list before trying again.',
    )

    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(onOpenChange).toHaveBeenCalledWith(false)
    expect(onCreate).toHaveBeenCalledTimes(1)
  })

  it('submits once while the first create is still pending', async () => {
    const user = userEvent.setup()
    let release!: () => void
    const onCreate = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          release = resolve
        }),
    )
    const { onOpenChange } = renderDialog({ defaultWorkspaceId: 'workspace-1', onCreate })
    const dialog = screen.getByRole('dialog', { name: 'Create library' })
    await user.type(field(dialog, 'textbox', /Library name/), 'Handbook')
    const submit = within(dialog).getByRole('button', { name: 'Create library' })

    await user.click(submit)
    expect(submit).toBeDisabled()
    expect(within(dialog).getByRole('button', { name: 'Close' })).toBeDisabled()
    expect(within(dialog).getByRole('button', { name: 'Cancel' })).toBeDisabled()
    await user.click(submit)
    await user.keyboard('{Escape}')
    expect(onCreate).toHaveBeenCalledTimes(1)
    expect(onOpenChange).not.toHaveBeenCalled()

    release()
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
  })
})
