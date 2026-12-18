import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import type { ReactNode } from 'react'
import { MemoryRouter } from 'react-router-dom'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { AppShell } from './AppShell'
import type * as PreferencesModule from './preferences-context'
import { BUILD_VERSION_TAG } from '@/shared/lib/build-version'
import { clearAccountTelemetryConsent } from '@/shared/lib/telemetry/consent'
import type { User } from '@/shared/types'

const layoutStyles = readFileSync(resolve(process.cwd(), 'src/styles/layout.css'), 'utf8')

const sessionUser = vi.hoisted<User>(() => ({
  id: 'principal-1',
  login: 'admin',
  displayName: 'Admin',
  role: 'admin',
}))

const mocks = vi.hoisted(() => ({
  app: {
    user: sessionUser,
    workspaces: [{ id: 'ws-1', slug: 'default', name: 'Default workspace' }],
    libraries: [{ id: 'library-1', name: 'Library' }],
    activeWorkspace: { id: 'ws-1', slug: 'default', name: 'Default workspace' },
    activeLibrary: { id: 'library-1', name: 'Library' },
    setActiveWorkspace: vi.fn(),
    setActiveLibrary: vi.fn(),
    logout: vi.fn(),
    sessionError: null as string | null,
  },
  prefs: {
    role: 'admin',
    theme: 'light',
    locale: 'en',
    devMode: false,
    sidebarCollapsed: false,
    setTheme: vi.fn(),
    setLocale: vi.fn(),
    setDevMode: vi.fn(),
    setSidebarCollapsed: vi.fn(),
  },
  getLatestVersion: vi.fn(),
}))

vi.mock('@/shared/contexts/app-context', () => ({ useApp: () => mocks.app }))
vi.mock('./preferences-context', async (importOriginal) => ({
  ...(await importOriginal<typeof PreferencesModule>()),
  usePreferences: () => mocks.prefs,
}))
vi.mock('@/shared/api/version', () => ({
  versionApi: { getLatestVersion: mocks.getLatestVersion },
}))

function renderShell(children: ReactNode = <div>page body</div>) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={['/dashboard']}>
        <AppShell>{children}</AppShell>
      </MemoryRouter>
    </QueryClientProvider>,
  )
}

describe('AppShell mobile navigation', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.getLatestVersion.mockResolvedValue({ version: '0.0.0', releasedAt: null })
  })

  it('dismisses the drawer from the keyboard alone', async () => {
    const user = userEvent.setup()
    renderShell()

    const trigger = screen.getByRole('button', { name: 'Menu' })
    await user.click(trigger)
    const drawer = screen.getByRole('dialog', { name: 'Menu' })
    expect(drawer).toContainElement(document.activeElement as HTMLElement)

    await user.keyboard('{Escape}')
    expect(drawer).not.toBeInTheDocument()
    await waitFor(() => expect(trigger).toHaveFocus())
  })

  it('dismisses the drawer with its named close action', async () => {
    const user = userEvent.setup()
    renderShell()

    const trigger = screen.getByRole('button', { name: 'Menu' })
    await user.click(trigger)
    const drawer = screen.getByRole('dialog', { name: 'Menu' })
    await user.click(within(drawer).getByRole('button', { name: 'Close' }))
    expect(drawer).not.toBeInTheDocument()
    await waitFor(() => expect(trigger).toHaveFocus())
  })
})

describe('AppShell sidebar label clipping', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.getLatestVersion.mockResolvedValue({ version: '0.0.0', releasedAt: null })
  })

  /**
   * jsdom only resolves the cascade for stylesheets it actually parses, so the
   * contract has to be injected the way the app loads it. A long label used to
   * be cut mid-glyph at the sidebar edge with no ellipsis because the flex
   * child defaulted to `min-width: auto`; the assertions below fail on that
   * CSS and pass once the span may shrink and the text is ellipsized.
   */
  it('ellipsizes a clipped nav label instead of cutting it mid-glyph', () => {
    const style = document.createElement('style')
    style.textContent = layoutStyles
    document.head.append(style)

    try {
      renderShell()

      const linkLabel = document.querySelector<HTMLElement>('.primary-nav a span')
      const groupHeading = document.querySelector<HTMLElement>('.nav-label')
      expect(linkLabel).not.toBeNull()
      expect(groupHeading).not.toBeNull()

      const labelStyle = getComputedStyle(linkLabel as HTMLElement)
      expect(labelStyle.textOverflow).toBe('ellipsis')
      expect(labelStyle.overflow).toBe('hidden')
      expect(labelStyle.minWidth).toBe('0px')

      const headingStyle = getComputedStyle(groupHeading as HTMLElement)
      expect(headingStyle.textOverflow).toBe('ellipsis')
      expect(headingStyle.overflow).toBe('hidden')
    } finally {
      style.remove()
    }
  })
})

describe('AppShell compact hierarchy', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.app.user.role = 'admin'
    mocks.app.sessionError = null
    mocks.prefs.sidebarCollapsed = false
    mocks.getLatestVersion.mockResolvedValue({ status: 'current' })
  })

  it('keeps every route, groups admin links, and provides a focusable skip target', () => {
    const { container } = renderShell()
    const nav = screen.getByRole('navigation', { name: 'Navigation' })
    expect(
      within(nav)
        .getAllByRole('link')
        .map((link) => link.getAttribute('href')),
    ).toEqual([
      '/dashboard',
      '/documents',
      '/graph',
      '/assistant',
      '/admin/libraries',
      '/admin/users',
      '/admin/access',
      '/admin/ai',
      '/admin/webhooks',
      '/admin/audit',
      '/admin/system',
    ])
    expect(container.querySelectorAll('.nav-label')).toHaveLength(3)
    expect(container.querySelector('.skip-link')).toHaveAttribute('href', '#main-content')
    expect(screen.getByRole('main')).toHaveAttribute('id', 'main-content')
    expect(screen.getByRole('main')).toHaveAttribute('tabindex', '-1')
    expect(container.querySelector('.mobile-drawer')).toBeNull()
  })

  it('filters admin routes for a non-admin', () => {
    mocks.app.user.role = 'viewer'
    renderShell()
    expect(
      screen.getAllByRole('link').some((link) => link.getAttribute('href')?.startsWith('/admin')),
    ).toBe(false)
  })

  it('names the collapsed-sidebar control and keeps mobile navigation expanded', async () => {
    mocks.prefs.sidebarCollapsed = true
    const user = userEvent.setup()
    renderShell()
    await user.click(screen.getByRole('button', { name: 'Expand navigation' }))
    expect(mocks.prefs.setSidebarCollapsed).toHaveBeenCalledWith(false)
    await user.click(screen.getByRole('button', { name: 'Menu' }))
    const drawer = screen.getByRole('dialog', { name: 'Menu' })
    expect(within(drawer).getByRole('link', { name: 'Documents' })).toHaveTextContent('Documents')
    await user.click(within(drawer).getByRole('link', { name: 'Documents' }))
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('keeps preferences and the full identity in one account menu', async () => {
    const user = userEvent.setup()
    renderShell()

    const actions = screen.getByRole('group', { name: 'App actions' })
    expect(within(actions).getAllByRole('button')).toHaveLength(2)
    expect(within(actions).queryByText('Admin')).not.toBeInTheDocument()
    const account = within(actions).getByRole('button', { name: 'User menu' })
    await user.click(account)
    const menu = screen.getByRole('menu')
    expect(within(menu).getByText('Admin')).toBeVisible()
    expect(within(menu).getByText('Role: Admin')).toBeVisible()
    expect(within(menu).getByRole('menuitemradio', { name: 'Light' })).toBeChecked()
    expect(within(menu).getByRole('menuitemradio', { name: 'English' })).toBeChecked()
    await user.click(within(menu).getByRole('menuitemradio', { name: 'Dark' }))
    expect(mocks.prefs.setTheme).toHaveBeenCalledWith('dark')
    await waitFor(() => expect(account).toHaveFocus())

    await user.click(account)
    await user.click(screen.getByRole('menuitemradio', { name: 'Русский' }))
    expect(mocks.prefs.setLocale).toHaveBeenCalledWith('ru')
    await user.click(account)
    await user.click(screen.getByRole('menuitem', { name: 'Sign out' }))
    expect(mocks.app.logout).toHaveBeenCalledTimes(1)
  })

  it('does not present a missing shell role as a confirmed viewer role', async () => {
    mocks.app.user.role = null
    renderShell()
    await userEvent.click(screen.getByRole('button', { name: 'User menu' }))
    const menu = within(screen.getByRole('menu'))
    expect(menu.getByText('Admin')).toBeVisible()
    expect(menu.queryByText(/^Role:/)).not.toBeInTheDocument()
    expect(menu.queryByRole('menuitem', { name: 'Users' })).not.toBeInTheDocument()
  })

  it('opens the command palette by keyboard and the scope switcher by header control', async () => {
    const user = userEvent.setup()
    renderShell()
    const search = screen.getByRole('button', { name: /Search or jump to/ })
    expect(search).toHaveAttribute('aria-keyshortcuts', 'Control+K Meta+K')
    act(() => search.focus())
    await user.keyboard('{Control>}k{/Control}')
    expect(screen.getByRole('dialog', { name: 'Search' })).toBeInTheDocument()
    expect(search).toHaveAttribute('aria-expanded', 'true')
    await user.keyboard('{Escape}')
    await waitFor(() => expect(search).toHaveFocus())
    await user.click(screen.getByRole('button', { name: /Default workspace.*Library/ }))
    expect(screen.getByRole('dialog', { name: 'Switch workspace & library' })).toBeInTheDocument()
  })

  it('does not open global search while the user is editing', async () => {
    const user = userEvent.setup()
    renderShell(<textarea aria-label="Draft" />)
    const draft = screen.getByRole('textbox', { name: 'Draft' })
    await user.click(draft)
    await user.keyboard('{Control>}k{/Control}')
    expect(draft).toHaveFocus()
    expect(screen.queryByRole('dialog', { name: 'Search' })).not.toBeInTheDocument()
  })

  it('preserves session and release notices', async () => {
    mocks.app.sessionError = 'Session temporarily unavailable'
    mocks.getLatestVersion.mockResolvedValue({
      status: 'update_available',
      latestVersion: '9.0.0',
      releaseUrl: 'https://example.com/release',
    })
    renderShell()
    expect(screen.getByRole('status')).toHaveTextContent('Session temporarily unavailable')
    expect(screen.getByRole('status').tagName).toBe('OUTPUT')
    const update = await screen.findByRole('link', { name: /Update available/ })
    expect(update).toHaveAttribute('href', 'https://example.com/release')
    expect(update).toHaveTextContent('Update available: v9.0.0')
    const version = screen.getByText(BUILD_VERSION_TAG)
    expect(update).toHaveAttribute('target', '_blank')
    expect(update).toHaveAttribute('rel', 'noreferrer')
    expect(version.parentElement).toBe(update.parentElement)
    expect(version.parentElement).toHaveAttribute('aria-live', 'polite')
    expect(version.nextElementSibling).toBe(update)
    expect(screen.getByRole('link', { name: 'API docs' })).toHaveAttribute('href', '/swagger.html')
    const github = screen.getByRole('link', { name: 'GitHub' })
    expect(github).toHaveAttribute('href', 'https://github.com/mlimarenko/IronRAG')
    expect(github).toHaveAttribute('target', '_blank')
    expect(github).toHaveAttribute('rel', 'noreferrer')
  })

  it('links an update without a release URL to the releases page', async () => {
    mocks.getLatestVersion.mockResolvedValue({
      status: 'update_available',
      latestVersion: '0.6.2',
      releaseUrl: null,
    })
    renderShell()
    expect(await screen.findByRole('link', { name: /Update available/ })).toHaveAttribute(
      'href',
      'https://github.com/mlimarenko/IronRAG/releases',
    )
  })

  it.each([
    { status: 'up_to_date', latestVersion: '0.6.2' },
    { status: 'unknown', latestVersion: '0.6.2' },
    { status: 'update_available', latestVersion: null },
    { status: 'update_available', latestVersion: '  ' },
  ])('hides update for $status and version $latestVersion', async (response) => {
    mocks.getLatestVersion.mockResolvedValue(response)
    renderShell()
    await waitFor(() => expect(mocks.getLatestVersion).toHaveBeenCalled())
    expect(screen.queryByRole('link', { name: /Update available/ })).not.toBeInTheDocument()
  })

  it('keeps the current version visible when the release request fails', async () => {
    mocks.getLatestVersion.mockRejectedValue(new Error('unavailable'))
    renderShell()
    expect(screen.getByText(BUILD_VERSION_TAG)).toBeInTheDocument()
    await waitFor(() => expect(mocks.getLatestVersion).toHaveBeenCalled())
    expect(screen.queryByRole('link', { name: /Update available/ })).not.toBeInTheDocument()
  })

  it('does not navigate to an unsafe release URL', async () => {
    mocks.getLatestVersion.mockResolvedValue({
      status: 'update_available',
      latestVersion: 'v0.6.2',
      releaseUrl: 'javascript:alert(1)',
    })
    renderShell()
    expect(await screen.findByRole('link', { name: 'Update available: v0.6.2' })).toHaveAttribute(
      'href',
      'https://github.com/mlimarenko/IronRAG/releases',
    )
  })
})

describe('AppShell analytics action', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.getLatestVersion.mockResolvedValue({ version: '0.0.0', releasedAt: null })
    clearAccountTelemetryConsent()
  })

  it('offers no grant for the signed-in account before its preference is ready', async () => {
    const user = userEvent.setup()
    renderShell()

    await user.click(screen.getByRole('button', { name: 'User menu' }))

    expect(screen.queryByRole('menuitem', { name: 'Turn on product analytics' })).toBeNull()
    expect(
      screen.getByRole('menuitem', { name: 'Telemetry setting is unavailable' }),
    ).toHaveAttribute('aria-disabled', 'true')
  })
})
