import { fireEvent, render, screen } from '@testing-library/react'
import { MemoryRouter, Route, Routes } from 'react-router-dom'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { LibraryRequired } from './LibraryState'
import { ScopeSwitcherContext } from './scope-switcher-context'

type AppMock = { libraries: Array<{ id: string; name: string }>; workspaces: Array<{ id: string }> }

const mocks = vi.hoisted<{ app: AppMock; role: string }>(() => ({
  app: { libraries: [], workspaces: [{ id: 'workspace-1' }] },
  role: 'admin',
}))

vi.mock('@/shared/contexts/app-context', () => ({
  useApp: () => mocks.app,
}))

// The create branch has to admit exactly who `AdminLayout` admits, so it reads
// the same preferences role that gate reads.
vi.mock('./preferences-context', () => ({
  usePreferences: () => ({ role: mocks.role }),
}))

function renderState({ withShell = true }: { withShell?: boolean } = {}) {
  const openScopeSwitcher = vi.fn()
  const state = <LibraryRequired title="Documents" />
  render(
    <MemoryRouter initialEntries={['/dashboard']}>
      <Routes>
        <Route
          path="/dashboard"
          element={
            withShell ? (
              <ScopeSwitcherContext.Provider value={{ openScopeSwitcher }}>
                {state}
              </ScopeSwitcherContext.Provider>
            ) : (
              state
            )
          }
        />
        <Route path="/admin/libraries" element={<div>libraries administration</div>} />
      </Routes>
    </MemoryRouter>,
  )
  return { openScopeSwitcher }
}

describe('LibraryRequired', () => {
  beforeEach(() => {
    mocks.app.libraries = [{ id: 'library-1', name: 'Library' }]
    mocks.role = 'admin'
  })

  it('opens the shell picker when there is something to pick', () => {
    const { openScopeSwitcher } = renderState()

    fireEvent.click(screen.getByRole('button', { name: 'Choose a library' }))
    expect(openScopeSwitcher).toHaveBeenCalledTimes(1)
  })

  it('links to library administration instead of promising a creation dialog', () => {
    mocks.app.libraries = []

    renderState()

    expect(screen.queryByRole('button', { name: 'Choose a library' })).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('link', { name: 'Go to Libraries' }))
    expect(screen.getByText('libraries administration')).toBeInTheDocument()
  })

  it('offers nothing to press to a reader who can neither pick nor create', () => {
    mocks.app.libraries = []
    mocks.role = 'viewer'

    renderState()

    expect(screen.queryByRole('button')).not.toBeInTheDocument()
    expect(screen.queryByRole('link')).not.toBeInTheDocument()
    expect(screen.getByText('Ask an administrator for access to a library.')).toBeInTheDocument()
  })

  it('offers no picker it cannot open outside the shell', () => {
    renderState({ withShell: false })

    expect(screen.queryByRole('button')).not.toBeInTheDocument()
  })
})
