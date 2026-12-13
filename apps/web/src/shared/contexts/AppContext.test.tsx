import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, useState } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ApiError } from '@/shared/api'
import type * as SharedAuthApi from '@/shared/api/auth'
import { shellViewerFixture } from '@/shared/api/mocks/fixtures/iam-session-resolve'
import { currentSessionEpoch, reportUnauthorizedResponse } from '@/shared/api/sessionLifecycle'
import { AppProvider } from '@/shared/contexts/AppContext'
import { useApp } from '@/shared/contexts/app-context'
import i18n from '@/shared/i18n'
import {
  requestTelemetryConsent,
  type TelemetryPreferencesApi,
} from '@/shared/lib/telemetry/accountConsent'
import {
  applyAccountTelemetryConsent,
  beginAccountTelemetryConsent,
  isTelemetryAllowed,
} from '@/shared/lib/telemetry/consent'

const { authApiMock, catalogMock } = vi.hoisted(() => ({
  authApiMock: {
    resolveSession: vi.fn(),
    login: vi.fn(),
    logout: vi.fn(),
    bootstrapSetup: vi.fn(),
  },
  catalogMock: {
    getCatalogLibrary: vi.fn(),
  },
}))

vi.mock('@/shared/api', () => ({
  authApi: authApiMock,
  Catalog: catalogMock,
  ApiError: class MockApiError extends Error {
    status: number
    body: Record<string, unknown>

    constructor(status: number, body: Record<string, unknown>) {
      super(String(body?.error ?? body?.message ?? `API error ${status}`))
      this.status = status
      this.body = body
    }
  },
}))

// The session lifecycle confirms a 401 against the auth facade directly, so the
// same mock has to stand for the module and for its barrel re-export.
vi.mock('@/shared/api/auth', async (importOriginal) => ({
  ...(await importOriginal<typeof SharedAuthApi>()),
  authApi: authApiMock,
}))

function AppContextProbe() {
  const {
    workspaces,
    activeWorkspace,
    libraries,
    activeLibrary,
    locale,
    isAuthenticated,
    isLoading,
    isSessionExpired,
    sessionError,
    ssoAvailable,
    login,
    logout,
    selectLibrary,
    setActiveLibrary,
    setActiveWorkspace,
    setLocale,
    beginSelectionWrite,
    refreshSession,
  } = useApp()
  const [selectResult, setSelectResult] = useState('none')
  const [refreshError, setRefreshError] = useState('none')
  const [writeGuard, setWriteGuard] = useState<ReturnType<typeof beginSelectionWrite> | null>(null)
  const [writeResult, setWriteResult] = useState('none')
  const alternate = libraries.find(({ id }) => id === 'lib-default-alt')

  return (
    <div>
      <div data-testid="locale">{locale}</div>
      <div data-testid="select-result">{selectResult}</div>
      <div data-testid="active-workspace">{activeWorkspace?.id ?? 'none'}</div>
      <div data-testid="active-library">{activeLibrary?.id ?? 'none'}</div>
      <div data-testid="active-library-name">{activeLibrary?.name ?? 'none'}</div>
      <div data-testid="refresh-error">{refreshError}</div>
      <div data-testid="authenticated">{isAuthenticated ? 'yes' : 'no'}</div>
      <div data-testid="loading">{isLoading ? 'yes' : 'no'}</div>
      <div data-testid="session-error">{sessionError ?? 'none'}</div>
      <div data-testid="session-expired">{isSessionExpired ? 'yes' : 'no'}</div>
      <div data-testid="sso-available">{ssoAvailable ? 'yes' : 'no'}</div>
      <div data-testid="selection-write">{writeResult}</div>
      <button type="button" onClick={() => setWriteGuard(beginSelectionWrite())}>
        Capture selection write
      </button>
      <button
        type="button"
        onClick={() =>
          setWriteResult(
            writeGuard === null
              ? 'none'
              : `${writeGuard.identityIsCurrent() ? 'identity' : 'stale'}:${
                  writeGuard.selectionIsCurrent() ? 'selection' : 'moved'
                }`,
          )
        }
      >
        Check selection write
      </button>
      <div data-testid="visible-libraries">{libraries.map((library) => library.id).join(',')}</div>
      <div data-testid="library-readiness">
        {libraries
          .map(
            (library) =>
              `${library.id}:${library.queryReady ? 'ready' : 'blocked'}:${library.missingBindingPurposes.join('|')}`,
          )
          .join(',')}
      </div>
      <button type="button" onClick={() => setLocale('ru')}>
        Set Russian
      </button>
      <button type="button" onClick={() => setLocale('en')}>
        Set English
      </button>
      <button type="button" onClick={() => void login('member@example.test', 'correct horse')}>
        Log in
      </button>
      <button type="button" onClick={() => void logout()}>
        Log out
      </button>
      <button
        type="button"
        onClick={() =>
          void refreshSession().catch((error: unknown) => {
            setRefreshError(error instanceof Error ? error.message : 'Session refresh failed')
          })
        }
      >
        Refresh session
      </button>
      <button type="button" onClick={() => selectLibrary('lib-qg-2')}>
        Open QG library
      </button>
      <button type="button" onClick={() => selectLibrary('missing')}>
        Open missing library
      </button>
      <button
        type="button"
        onClick={() =>
          setSelectResult(selectLibrary('lib-outside-sample') ? 'selected' : 'rejected')
        }
      >
        Open out-of-sample library
      </button>
      {/* A link carries a library id and nothing more, and it may name one that
          lives in a workspace other than the one on screen. */}
      <button type="button" onClick={() => selectLibrary('lib-elsewhere')}>
        Open library from another workspace
      </button>
      {/* Admin screens hand over a fully loaded library from another workspace
          and nothing else — one writer for the whole transition. */}
      <button
        type="button"
        onClick={() =>
          void setActiveLibrary({
            id: 'lib-qg-2',
            workspaceId: 'ws-qg',
            name: 'Quality Gate 2026-04-12',
            createdAt: '',
            includeDocumentHintInMcpAnswers: true,
            ingestionReady: true,
            queryReady: true,
            missingBindingPurposes: [],
          })
        }
      >
        Set library from another workspace
      </button>
      {alternate && (
        <button type="button" onClick={() => void setActiveLibrary(alternate)}>
          Set another library in this workspace
        </button>
      )}
      {workspaces.map((workspace) => (
        <button key={workspace.id} onClick={() => setActiveWorkspace(workspace)} type="button">
          {workspace.name}
        </button>
      ))}
    </div>
  )
}

// Emulates the server's shell bootstrap: the requested workspace wins when the
// caller may see it, otherwise the first one, and the active library is the
// requested one when it belongs to that workspace, otherwise the first there.
function makeSession(
  selection: {
    activeWorkspaceId?: string
    activeLibraryId?: string
    principalId?: string
  } = {},
) {
  const activeWorkspaceId = ['ws-default', 'ws-qg'].includes(selection.activeWorkspaceId ?? '')
    ? selection.activeWorkspaceId!
    : 'ws-default'
  const activeLibraryId =
    activeWorkspaceId === 'ws-qg'
      ? ([
          'lib-qg-1',
          'lib-qg-2',
          'lib-router-missing',
          'lib-embed-missing',
          'lib-extract-text-missing',
          'lib-agent-missing',
        ].find((id) => id === selection.activeLibraryId) ?? 'lib-qg-1')
      : 'lib-default'
  return {
    mode: 'authenticated' as const,
    locale: 'en',
    session: { id: 'session-1', expiresAt: '2026-04-12T12:00:00Z' },
    me: {
      principal: { id: selection.principalId ?? 'principal-1', displayLabel: 'Admin User' },
      user: { login: 'admin', displayName: 'Admin User' },
    },
    shellBootstrap: {
      viewer: {
        ...shellViewerFixture,
        principalId: selection.principalId ?? shellViewerFixture.principalId,
      },
      activeWorkspaceId,
      activeLibraryId,
      workspaces: [
        { id: 'ws-default', slug: 'default', name: 'Default workspace' },
        { id: 'ws-qg', slug: 'qg', name: 'Quality Gates' },
      ],
      libraries: [
        {
          id: 'lib-default',
          workspaceId: 'ws-default',
          slug: 'default-library',
          name: 'Default library',
          ingestionReady: true,
          missingBindingPurposes: [],
        },
        {
          id: 'lib-qg-1',
          workspaceId: 'ws-qg',
          slug: 'qg-lib-1',
          name: 'QG Lib Test',
          ingestionReady: true,
          missingBindingPurposes: [],
        },
        {
          id: 'lib-qg-2',
          workspaceId: 'ws-qg',
          slug: 'qg-lib-2',
          name: 'Quality Gate 2026-04-12',
          ingestionReady: true,
          missingBindingPurposes: [],
        },
        {
          id: 'lib-router-missing',
          workspaceId: 'ws-qg',
          slug: 'router-missing',
          name: 'Router Missing',
          ingestionReady: true,
          missingBindingPurposes: ['embed_chunk', 'query_compile', 'query_answer', 'extract_text'],
        },
        {
          id: 'lib-embed-missing',
          workspaceId: 'ws-qg',
          slug: 'embed-missing',
          name: 'Embedding Missing',
          ingestionReady: true,
          missingBindingPurposes: ['embed_chunk'],
        },
        {
          id: 'lib-extract-text-missing',
          workspaceId: 'ws-qg',
          slug: 'extract-text-missing',
          name: 'Extract Text Missing',
          ingestionReady: false,
          missingBindingPurposes: ['extract_text', 'extract_graph'],
        },
        {
          id: 'lib-agent-missing',
          workspaceId: 'ws-qg',
          slug: 'agent-missing',
          name: 'Agent Missing',
          ingestionReady: true,
          missingBindingPurposes: ['agent'],
        },
      ],
    },
    bootstrapStatus: { setupRequired: false, ssoAvailable: false },
    message: null,
  }
}

// The server builds the library page from the workspace it considers active
// (apps/api/src/interfaces/shell.rs), so the shell never carries libraries of a
// workspace it is not currently on.
function activeWorkspaceSession(
  selection: { activeWorkspaceId?: string; activeLibraryId?: string } = {},
) {
  const session = makeSession(selection)
  session.shellBootstrap.libraries = session.shellBootstrap.libraries.filter(
    (library) => library.workspaceId === session.shellBootstrap.activeWorkspaceId,
  )
  return session
}

const PRINCIPAL = 'principal-1'

// Either answer a test can hand the session endpoint.
type SessionAnswer = ReturnType<typeof makeSession> | ReturnType<typeof guestSession>

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((settle, fail) => {
    resolve = settle
    reject = fail
  })
  return { promise, resolve, reject }
}

// The session endpoint answered with nobody signed in: the browser holds no
// session at all.
function guestSession() {
  return {
    mode: 'guest' as const,
    locale: 'en',
    session: null,
    me: null,
    shellBootstrap: null,
    bootstrapStatus: { setupRequired: false },
    message: null,
  }
}

// A third workspace, so two switches in a row both land on a workspace whose
// libraries the loaded sample does not carry.
const ARCHIVE_WORKSPACE = { id: 'ws-archive', slug: 'archive', name: 'Archive' }

// A signed-in shell carrying only its active workspace's libraries, plus a third
// workspace: switching to X or Y lands on a workspace whose sample has to be
// fetched.
function unloadedSession() {
  const session = activeWorkspaceSession()
  session.shellBootstrap.workspaces = [...session.shellBootstrap.workspaces, ARCHIVE_WORKSPACE]
  return session
}

// The server's answer for one pinned workspace: its own active workspace, its
// own library sample.
function sessionInWorkspace(workspaceId: string, libraryId: string, name = `Library ${libraryId}`) {
  const session = makeSession()
  session.shellBootstrap.workspaces = [...session.shellBootstrap.workspaces, ARCHIVE_WORKSPACE]
  session.shellBootstrap.activeWorkspaceId = workspaceId
  session.shellBootstrap.activeLibraryId = libraryId
  session.shellBootstrap.libraries = [
    {
      id: libraryId,
      workspaceId,
      slug: `slug-${libraryId}`,
      name,
      ingestionReady: true,
      missingBindingPurposes: [],
    },
  ]
  return session
}

function storeScope(scope: { workspaceId?: string; libraryId?: string }) {
  localStorage.setItem(`ironrag.v1.scope.${PRINCIPAL}`, JSON.stringify(scope))
}

function storedScope(): { workspaceId?: string; libraryId?: string } {
  const raw = localStorage.getItem(`ironrag.v1.scope.${PRINCIPAL}`)
  return raw === null ? {} : (JSON.parse(raw) as { workspaceId?: string; libraryId?: string })
}

describe('AppContext workspace-library scoping', () => {
  let container: HTMLDivElement
  let root: Root | null

  beforeEach(() => {
    vi.clearAllMocks()
    ;(
      globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }
    ).IS_REACT_ACT_ENVIRONMENT = true
    localStorage.clear()
    container = document.createElement('div')
    document.body.appendChild(container)
    root = null
  })

  afterEach(async () => {
    if (root) {
      await act(async () => {
        root?.unmount()
      })
    }
    container.remove()
  })

  // Held so a test can seed cached server state and then ask whether crossing
  // an identity boundary took it away.
  let queryClient: QueryClient

  async function flushUi() {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
  }

  function clickButton(label: string) {
    Array.from(container.querySelectorAll('button'))
      .find((button) => button.textContent === label)
      ?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
  }

  async function renderProbe() {
    queryClient = new QueryClient()
    await act(async () => {
      root = createRoot(container)
      root.render(
        // The provider owns the identity boundary over cached server state, so
        // it reads the query client the way the real app supplies it.
        <QueryClientProvider client={queryClient}>
          <AppProvider>
            <AppContextProbe />
          </AppProvider>
        </QueryClientProvider>,
      )
    })

    await flushUi()
    await flushUi()
  }

  // A workspace can hold thousands of libraries while the bootstrap carries a
  // bounded sample, so the remembered one is usually absent from it. Treating
  // "absent from the sample" as "gone" snapped the selection back to the first
  // library on every reload — and overwrote the stored id, so the choice could
  // never be recovered.
  function catalogLibrary(id: string, workspaceId: string) {
    return {
      data: {
        id,
        workspaceId,
        slug: `slug-${id}`,
        displayName: `Library ${id}`,
        includeDocumentHintInMcpAnswers: false,
        ingestionReadiness: { ready: true },
        runtimeReadiness: { missingBindingPurposes: [] },
      },
    }
  }

  it('resolves a remembered library that the bootstrap sample does not carry', async () => {
    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-outside-sample' })
    authApiMock.resolveSession.mockResolvedValue(makeSession({ activeWorkspaceId: 'ws-qg' }))
    catalogMock.getCatalogLibrary.mockResolvedValue(catalogLibrary('lib-outside-sample', 'ws-qg'))

    await renderProbe()
    await flushUi()

    expect(catalogMock.getCatalogLibrary).toHaveBeenCalledWith({
      path: { libraryId: 'lib-outside-sample' },
    })
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-outside-sample',
    )
    expect(storedScope().libraryId).toBe('lib-outside-sample')
  })

  it('keeps the remembered library id while the server has not answered yet', async () => {
    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-outside-sample' })
    authApiMock.resolveSession.mockResolvedValue(makeSession({ activeWorkspaceId: 'ws-qg' }))
    catalogMock.getCatalogLibrary.mockReturnValue(new Promise(() => undefined))

    await renderProbe()

    // The pending request must not cost the person their selection: a slow or
    // hanging lookup used to be indistinguishable from a deleted library.
    expect(storedScope().libraryId).toBe('lib-outside-sample')
  })

  it('keeps the remembered library when the lookup fails for transport reasons', async () => {
    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-outside-sample' })
    authApiMock.resolveSession.mockResolvedValue(makeSession({ activeWorkspaceId: 'ws-qg' }))
    catalogMock.getCatalogLibrary.mockRejectedValue(new ApiError(503, { error: 'unavailable' }))

    await renderProbe()
    await flushUi()

    // A flaky network is not evidence that the library disappeared.
    expect(storedScope().libraryId).toBe('lib-outside-sample')
  })

  it('synchronizes document language with persisted locale, switches and remount', async () => {
    const previousLanguage = document.documentElement.getAttribute('lang')
    document.documentElement.lang = 'en'
    localStorage.setItem('ironrag.v1.locale', 'ru')
    authApiMock.resolveSession.mockResolvedValue(makeSession())

    try {
      await renderProbe()
      expect(container.querySelector('[data-testid="locale"]')?.textContent).toBe('ru')
      expect(document.documentElement.lang).toBe('ru')

      for (const [language, buttonText] of [
        ['en', 'Set English'],
        ['ru', 'Set Russian'],
      ]) {
        const button = Array.from(container.querySelectorAll('button')).find(
          (element) => element.textContent === buttonText,
        )
        expect(button).toBeDefined()
        await act(async () => {
          button?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
        })
        expect(container.querySelector('[data-testid="locale"]')?.textContent).toBe(language)
        expect(document.documentElement.lang).toBe(language)
      }

      await act(async () => root?.unmount())
      root = null
      document.documentElement.lang = 'en'
      await renderProbe()
      expect(document.documentElement.lang).toBe('ru')
    } finally {
      if (previousLanguage === null) document.documentElement.removeAttribute('lang')
      else document.documentElement.lang = previousLanguage
    }
  })

  it('falls back to a supported locale when persisted and server values are unknown', async () => {
    localStorage.setItem('ironrag.v1.locale', 'unsupported')
    authApiMock.resolveSession.mockResolvedValue({ ...makeSession(), locale: 'unknown' })

    await renderProbe()

    expect(container.querySelector('[data-testid="locale"]')?.textContent).toBe('en')
    expect(localStorage.getItem('ironrag.v1.locale')).toBe('en')
  })

  it('surfaces SSO only when the server explicitly marks it available', async () => {
    const session = makeSession()
    authApiMock.resolveSession.mockResolvedValue({
      ...session,
      bootstrapStatus: { ...session.bootstrapStatus, ssoAvailable: true },
    })

    await renderProbe()

    expect(container.querySelector('[data-testid="sso-available"]')?.textContent).toBe('yes')
  })

  it('hides SSO when the server does not mark it available', async () => {
    authApiMock.resolveSession.mockResolvedValue(makeSession())

    await renderProbe()

    expect(container.querySelector('[data-testid="sso-available"]')?.textContent).toBe('no')
  })

  it('persists the selected locale even if the i18n update fails', async () => {
    authApiMock.resolveSession.mockResolvedValue(makeSession())
    const originalChangeLanguage = i18n.changeLanguage.bind(i18n)
    const changeLanguage = vi
      .spyOn(i18n, 'changeLanguage')
      .mockImplementation((language, ...args) =>
        language === 'ru'
          ? Promise.reject(new Error('offline'))
          : originalChangeLanguage(language, ...args),
      )

    await renderProbe()

    const setRussianButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Set Russian',
    )
    await act(async () => {
      setRussianButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })

    expect(changeLanguage).toHaveBeenLastCalledWith('ru')
    expect(localStorage.getItem('ironrag.v1.locale')).toBe('ru')
    expect(container.querySelector('[data-testid="locale"]')?.textContent).toBe('ru')
  })

  it('ignores device-wide workspace and library storage keys', async () => {
    // Neither the pre-1.0 keys nor the device-wide ones may steer a selection:
    // a scope belongs to a principal, and only the principal-keyed entry counts.
    localStorage.setItem('ironrag_active_workspace', 'ws-qg')
    localStorage.setItem('ironrag_active_library', 'lib-qg-1')
    localStorage.setItem('ironrag.v1.active-workspace', 'ws-qg')
    localStorage.setItem('ironrag.v1.active-library', 'lib-qg-1')
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )

    await renderProbe()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-default',
    )
  })

  it('keeps the active library inside the selected workspace on session restore', async () => {
    storeScope({ workspaceId: 'ws-default', libraryId: 'lib-qg-1' })
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )

    await renderProbe()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-default',
    )
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toBe(
      'lib-default',
    )
  })

  it('selects the first library and filters visible libraries when workspace changes', async () => {
    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-qg-1' })
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )

    await renderProbe()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('ws-qg')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-1')
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toBe(
      'lib-qg-1,lib-qg-2,lib-router-missing,lib-embed-missing,lib-extract-text-missing,lib-agent-missing',
    )

    const defaultWorkspaceButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Default workspace',
    )
    expect(defaultWorkspaceButton).toBeTruthy()

    await act(async () => {
      defaultWorkspaceButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await flushUi()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-default',
    )
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toBe(
      'lib-default',
    )
  })

  it('re-resolves the session when the target workspace has no locally known library', async () => {
    // The bootstrap only carries a bounded sample of the ACTIVE workspace's
    // libraries, so switching workspaces cannot be answered from loaded state.
    const scoped = makeSession({ activeWorkspaceId: 'ws-qg', activeLibraryId: 'lib-qg-1' })
    scoped.shellBootstrap.libraries = scoped.shellBootstrap.libraries.filter(
      (library) => library.workspaceId === 'ws-qg',
    )
    const switched = makeSession()
    switched.shellBootstrap.libraries = switched.shellBootstrap.libraries.filter(
      (library) => library.workspaceId === 'ws-default',
    )

    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-qg-1' })
    authApiMock.resolveSession.mockResolvedValueOnce(scoped).mockResolvedValueOnce(switched)

    await renderProbe()
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-1')
    const callsBeforeSwitch = authApiMock.resolveSession.mock.calls.length

    const defaultWorkspaceButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Default workspace',
    )
    await act(async () => {
      defaultWorkspaceButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await flushUi()

    expect(authApiMock.resolveSession.mock.calls.length).toBeGreaterThan(callsBeforeSwitch)
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-default',
    )
  })

  it('lands on the chosen workspace and its library with one scope action', async () => {
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(activeWorkspaceSession(selection)),
    )

    await renderProbe()
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )

    await act(async () => clickButton('Quality Gates'))
    await flushUi()
    await flushUi()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('ws-qg')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-1')
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-qg-1' })
    // The mechanism, not just the outcome: the target workspace is unknown to
    // the loaded state, so it can only be reached by asking for it by name.
    expect(
      authApiMock.resolveSession.mock.calls.some(
        ([selection]) => selection?.activeWorkspaceId === 'ws-qg',
      ),
    ).toBe(true)
  })

  it('opens a library the bounded sample does not carry', async () => {
    // "Absent from the sample" is not "does not exist": reporting the pair
    // invalid is how a deep link to a library outside the sample was ignored.
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(activeWorkspaceSession(selection)),
    )
    catalogMock.getCatalogLibrary.mockResolvedValue(catalogLibrary('lib-outside-sample', 'ws-qg'))

    await renderProbe()

    const openOutsideButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Open out-of-sample library',
    )
    await act(async () => {
      openOutsideButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await flushUi()

    expect(container.querySelector('[data-testid="select-result"]')?.textContent).toBe('selected')
    expect(catalogMock.getCatalogLibrary).toHaveBeenCalledWith({
      path: { libraryId: 'lib-outside-sample' },
    })
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('ws-qg')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-outside-sample',
    )
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-outside-sample' })
  })

  it('moves to the workspace that owns a library named only by id', async () => {
    // A link carries a library id and nothing else, and the workspace it is
    // opened from is not necessarily the one that owns it. Landing the library
    // while leaving the workspace behind tears the scope: the shell then reads
    // one workspace's configuration under another workspace's name — which is
    // how an AI-config link opened on the wrong library's bindings.
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(activeWorkspaceSession(selection)),
    )
    catalogMock.getCatalogLibrary.mockResolvedValue(catalogLibrary('lib-elsewhere', 'ws-qg'))

    await renderProbe()
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )

    const openElsewhereButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Open library from another workspace',
    )
    expect(openElsewhereButton).toBeTruthy()
    await act(async () => {
      openElsewhereButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await flushUi()
    await flushUi()
    await flushUi()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('ws-qg')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-elsewhere',
    )
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-elsewhere' })
    // The loaded sample belongs to the workspace being LEFT, so every library
    // picker stays empty unless the shell is asked again for the one entered.
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toContain(
      'lib-qg-1',
    )
  })

  it('moves the workspace with the library when only the library is set', async () => {
    // Admin screens hand a fully loaded library from another workspace straight
    // to the setter. Because the setter did not move the workspace, each such
    // caller had to write it separately — two writers of one transition, the
    // shape that lost the switch in the scope dialog. One writer now, and it
    // costs exactly one session refresh: the sample of the workspace entered.
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(activeWorkspaceSession(selection)),
    )

    await renderProbe()
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )
    const callsBefore = authApiMock.resolveSession.mock.calls.length

    const setElsewhereButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Set library from another workspace',
    )
    expect(setElsewhereButton).toBeTruthy()
    await act(async () => {
      setElsewhereButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await flushUi()
    await flushUi()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('ws-qg')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-2')
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-qg-2' })
    // A second writer would have refreshed the session on its own account; the
    // hint-free answer it applied is what this path must not pay for twice.
    expect(authApiMock.resolveSession.mock.calls.length - callsBefore).toBe(2)
  })

  it('keeps the previous scope if a pinned read replies with a different library', async () => {
    const initial = activeWorkspaceSession()
    initial.shellBootstrap.workspaces = initial.shellBootstrap.workspaces.filter(
      ({ id }) => id === 'ws-default',
    )
    authApiMock.resolveSession
      .mockResolvedValueOnce(initial)
      .mockResolvedValueOnce(activeWorkspaceSession({ activeWorkspaceId: 'ws-qg' }))

    await renderProbe()
    await act(async () => clickButton('Set library from another workspace'))

    expect(authApiMock.resolveSession.mock.calls.slice(1)).toEqual([
      [{ activeWorkspaceId: 'ws-qg', activeLibraryId: 'lib-qg-2' }],
    ])
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-default',
    )
    expect(storedScope()).toEqual({ workspaceId: 'ws-default', libraryId: 'lib-default' })
  })

  it('ignores a pinned scope read ending after sign-out', async () => {
    const initial = activeWorkspaceSession()
    initial.shellBootstrap.workspaces = initial.shellBootstrap.workspaces.filter(
      ({ id }) => id === 'ws-default',
    )
    const pinned = deferred<SessionAnswer>()
    authApiMock.resolveSession.mockResolvedValueOnce(initial).mockReturnValueOnce(pinned.promise)
    authApiMock.logout.mockResolvedValueOnce(undefined)

    await renderProbe()
    await act(async () => clickButton('Set library from another workspace'))
    expect(authApiMock.resolveSession).toHaveBeenLastCalledWith({
      activeWorkspaceId: 'ws-qg',
      activeLibraryId: 'lib-qg-2',
    })

    await act(async () => clickButton('Log out'))
    await act(async () => {
      pinned.resolve(
        activeWorkspaceSession({ activeWorkspaceId: 'ws-qg', activeLibraryId: 'lib-qg-2' }),
      )
    })

    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('none')
    expect(storedScope()).toEqual({ workspaceId: 'ws-default', libraryId: 'lib-default' })
  })

  it('keeps a newer library choice in the same workspace when an older pinned read returns', async () => {
    const initial = activeWorkspaceSession()
    initial.shellBootstrap.workspaces = initial.shellBootstrap.workspaces.filter(
      ({ id }) => id === 'ws-default',
    )
    initial.shellBootstrap.libraries.push({
      ...initial.shellBootstrap.libraries[0]!,
      id: 'lib-default-alt',
      name: 'Another default library',
      slug: 'another-default-library',
    })
    const pinned = deferred<SessionAnswer>()
    authApiMock.resolveSession.mockResolvedValueOnce(initial).mockReturnValueOnce(pinned.promise)

    await renderProbe()
    await act(async () => clickButton('Set library from another workspace'))
    expect(authApiMock.resolveSession).toHaveBeenLastCalledWith({
      activeWorkspaceId: 'ws-qg',
      activeLibraryId: 'lib-qg-2',
    })
    await act(async () => clickButton('Set another library in this workspace'))
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-default-alt',
    )

    await act(async () => {
      pinned.resolve(
        activeWorkspaceSession({ activeWorkspaceId: 'ws-qg', activeLibraryId: 'lib-qg-2' }),
      )
    })

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-default-alt',
    )
    expect(storedScope()).toEqual({ workspaceId: 'ws-default', libraryId: 'lib-default-alt' })
  })

  it('finishes loading the committed workspace even when a newer library attempt never commits', async () => {
    const workspace = deferred<SessionAnswer>()
    authApiMock.resolveSession
      .mockResolvedValueOnce(unloadedSession())
      .mockReturnValueOnce(workspace.promise)
      .mockResolvedValueOnce(sessionInWorkspace('ws-qg', 'lib-qg-1'))

    await renderProbe()
    await act(async () => clickButton('Quality Gates'))
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('ws-qg')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('none')

    // The newer Open attempt ends without a library to commit.
    await act(async () => clickButton('Capture selection write'))
    await act(async () => workspace.resolve(unloadedSession()))

    expect(authApiMock.resolveSession).toHaveBeenLastCalledWith({ activeWorkspaceId: 'ws-qg' })
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-1')
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-qg-1' })
  })

  it('loads the workspace sample when a library is chosen before the first sample arrives', async () => {
    const old = deferred<SessionAnswer>()
    authApiMock.resolveSession
      .mockResolvedValueOnce(unloadedSession())
      .mockReturnValueOnce(old.promise)
      .mockResolvedValueOnce(activeWorkspaceSession({ activeWorkspaceId: 'ws-qg' }))

    await renderProbe()
    await act(async () => clickButton('Quality Gates'))
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toBe('')
    await act(async () => clickButton('Set library from another workspace'))
    expect(authApiMock.resolveSession).toHaveBeenCalledTimes(3)

    await act(async () => old.resolve(sessionInWorkspace('ws-qg', 'lib-qg-1')))

    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-2')
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toContain(
      'lib-qg-2',
    )
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-qg-2' })
  })

  it('retires a captured write when the workspace or identity moves on', async () => {
    // A create captured before its POST may answer after the reader moved to
    // another workspace or signed out. Neither late answer may land.
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )
    authApiMock.logout.mockResolvedValue(undefined)

    await renderProbe()
    await act(async () => {
      clickButton('Capture selection write')
    })
    await act(async () => {
      clickButton('Check selection write')
    })
    expect(container.querySelector('[data-testid="selection-write"]')?.textContent).toBe(
      'identity:selection',
    )

    await act(async () => {
      clickButton('Quality Gates')
    })
    await flushUi()
    await act(async () => {
      clickButton('Check selection write')
    })
    expect(container.querySelector('[data-testid="selection-write"]')?.textContent).toBe(
      'identity:moved',
    )

    await act(async () => {
      clickButton('Log out')
    })
    await flushUi()
    await act(async () => {
      clickButton('Check selection write')
    })
    expect(container.querySelector('[data-testid="selection-write"]')?.textContent).toBe(
      'stale:moved',
    )
  })

  it('surfaces a session refresh failure after switching to an unloaded workspace', async () => {
    const scoped = makeSession({ activeWorkspaceId: 'ws-qg', activeLibraryId: 'lib-qg-1' })
    scoped.shellBootstrap.libraries = scoped.shellBootstrap.libraries.filter(
      (library) => library.workspaceId === 'ws-qg',
    )

    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-qg-1' })
    authApiMock.resolveSession.mockResolvedValueOnce(scoped)

    await renderProbe()

    authApiMock.resolveSession.mockRejectedValue(new Error('Session refresh unavailable'))
    const defaultWorkspaceButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Default workspace',
    )
    await act(async () => {
      defaultWorkspaceButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })
    await flushUi()

    expect(container.querySelector('[data-testid="session-error"]')?.textContent).toBe(
      'Session refresh unavailable',
    )
  })

  it.each(['success', 'failure'])(
    'ignores a late refresh %s after another save',
    async (outcome) => {
      const saved = (name: string) => sessionInWorkspace('ws-qg', 'lib-qg-2', name)
      const earlier = deferred<SessionAnswer>()
      authApiMock.resolveSession
        .mockResolvedValueOnce(saved('Original name'))
        .mockReturnValueOnce(earlier.promise)
        .mockResolvedValueOnce(saved('Newest name'))

      await renderProbe()
      const refreshError = () =>
        container.querySelector('[data-testid="refresh-error"]')?.textContent

      await act(async () => clickButton('Refresh session'))
      await act(async () => clickButton('Refresh session'))
      await act(async () => {
        if (outcome === 'success') earlier.resolve(saved('Earlier name'))
        else earlier.reject(new Error('Earlier refresh failed'))
      })
      await flushUi()
      expect(refreshError()).toBe('none')
      expect(container.querySelector('[data-testid="active-library-name"]')?.textContent).toBe(
        'Newest name',
      )

      authApiMock.resolveSession.mockRejectedValueOnce(new Error('Current refresh failed'))
      await act(async () => clickButton('Refresh session'))
      expect(refreshError()).toBe('Current refresh failed')
    },
  )

  it('preserves missing binding purposes while deriving readiness from executable query bindings', async () => {
    storeScope({ workspaceId: 'ws-qg' })
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )

    await renderProbe()

    expect(container.querySelector('[data-testid="library-readiness"]')?.textContent).toContain(
      'lib-router-missing:blocked:embed_chunk|query_compile|query_answer|extract_text',
    )
    expect(container.querySelector('[data-testid="library-readiness"]')?.textContent).toContain(
      'lib-embed-missing:blocked:embed_chunk',
    )
    expect(container.querySelector('[data-testid="library-readiness"]')?.textContent).toContain(
      'lib-extract-text-missing:ready:extract_text|extract_graph',
    )
    expect(container.querySelector('[data-testid="library-readiness"]')?.textContent).toContain(
      'lib-agent-missing:blocked:agent',
    )
  })

  it('surfaces session resolution failures and completes loading', async () => {
    authApiMock.resolveSession.mockRejectedValue(new Error('Session service unavailable'))

    await renderProbe()

    expect(container.querySelector('[data-testid="loading"]')?.textContent).toBe('no')
    expect(container.querySelector('[data-testid="session-error"]')?.textContent).toBe(
      'Session service unavailable',
    )
    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
  })

  // The identity boundary exists to stop one principal's cached server state
  // from being read by the next one. Moving it out of a passive effect fixed a
  // wedged landing page, but nothing covered the property the boundary is FOR:
  // with the clear deleted outright the whole suite still passed, so the guard
  // could have been removed by accident and no test would have said a word.
  it('takes the departing principal cached server state with it', async () => {
    authApiMock.resolveSession
      .mockResolvedValueOnce(makeSession({ principalId: 'principal-1' }))
      .mockResolvedValueOnce(makeSession({ principalId: 'principal-2' }))
    authApiMock.login.mockResolvedValue({ id: 'session-2' })

    await renderProbe()
    queryClient.setQueryData(['documents', 'principal-1'], 'first principal payload')

    const logInButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Log in',
    )
    await act(async () => {
      logInButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      await Promise.resolve()
    })
    await flushUi()

    expect(queryClient.getQueryData(['documents', 'principal-1'])).toBeUndefined()
  })

  // The other half, and the reason the boundary keys on the principal rather
  // than firing on every resolve: a re-resolve for the SAME person must not
  // throw away what the screens have already loaded.
  it('keeps cached server state when the same principal resolves again', async () => {
    authApiMock.resolveSession.mockResolvedValue(makeSession({ principalId: 'principal-1' }))
    authApiMock.login.mockResolvedValue({ id: 'session-2' })

    await renderProbe()
    queryClient.setQueryData(['documents', 'principal-1'], 'same principal payload')

    const logInButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Log in',
    )
    await act(async () => {
      logInButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      await Promise.resolve()
    })
    await flushUi()

    expect(queryClient.getQueryData(['documents', 'principal-1'])).toBe('same principal payload')
  })

  it('restores a session after login and clears local state after a failed logout', async () => {
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )
    authApiMock.login.mockResolvedValue({ id: 'session-2' })
    authApiMock.logout.mockRejectedValue(new Error('network unavailable'))

    await renderProbe()

    const logInButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Log in',
    )
    await act(async () => {
      logInButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      await Promise.resolve()
    })
    await flushUi()

    expect(authApiMock.login).toHaveBeenCalledWith('member@example.test', 'correct horse')
    expect(authApiMock.resolveSession).toHaveBeenCalledTimes(2)
    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('yes')

    const logOutButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Log out',
    )
    await act(async () => {
      logOutButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      await Promise.resolve()
    })

    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('none')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('none')
  })

  it('signs out and stops telemetry immediately without waiting for a queued denial', async () => {
    authApiMock.resolveSession.mockResolvedValue(makeSession())
    let resolveGrant!: () => void
    const pendingGrant = new Promise<void>((resolve) => {
      resolveGrant = resolve
    })
    let resolveLogout!: () => void
    const pendingLogout = new Promise<void>((resolve) => {
      resolveLogout = resolve
    })
    authApiMock.logout.mockReturnValue(pendingLogout)
    const api: TelemetryPreferencesApi = {
      load: vi.fn(),
      seed: vi.fn(),
      update: vi.fn(async (_principal, choice) => {
        if (choice === 'granted') await pendingGrant
        return { telemetryConsent: choice }
      }),
    }
    await renderProbe()
    beginAccountTelemetryConsent(PRINCIPAL)
    applyAccountTelemetryConsent(PRINCIPAL, 'granted')
    const grant = requestTelemetryConsent('granted', api)
    await Promise.resolve()
    const denial = requestTelemetryConsent('denied', api)
    const button = Array.from(container.querySelectorAll('button')).find(
      (item) => item.textContent === 'Log out',
    )
    await act(async () => {
      button?.click()
    })
    expect(authApiMock.logout).toHaveBeenCalledTimes(1)
    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
    expect(container.querySelector('[data-testid="session-error"]')?.textContent).toBe('none')
    expect(isTelemetryAllowed()).toBe(false)
    resolveGrant()
    resolveLogout()
    await Promise.all([grant, denial, pendingLogout])
  })

  it('stops granted telemetry before the logout request finishes', async () => {
    authApiMock.resolveSession.mockResolvedValue(makeSession())
    let resolveLogout!: () => void
    const pendingLogout = new Promise<void>((resolve) => {
      resolveLogout = resolve
    })
    authApiMock.logout.mockReturnValue(pendingLogout)
    await renderProbe()
    beginAccountTelemetryConsent(PRINCIPAL)
    applyAccountTelemetryConsent(PRINCIPAL, 'granted')
    expect(isTelemetryAllowed()).toBe(true)
    const button = Array.from(container.querySelectorAll('button')).find(
      (item) => item.textContent === 'Log out',
    )
    await act(async () => {
      button?.click()
    })
    expect(isTelemetryAllowed()).toBe(false)
    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
    resolveLogout()
    await pendingLogout
  })

  it.each(['success', 'failure'] as const)(
    'finishes a pending logout before the next login when logout reports %s',
    async (result) => {
      let finishLogout!: () => void
      let failLogout!: (error: Error) => void
      const pendingLogout = new Promise<void>((resolve, reject) => {
        finishLogout = resolve
        failLogout = reject
      })
      let cookie = 'principal-1'
      authApiMock.resolveSession
        .mockResolvedValueOnce(makeSession({ principalId: 'principal-1' }))
        .mockResolvedValue(makeSession({ principalId: 'principal-2' }))
      authApiMock.logout.mockImplementation(async () => {
        await pendingLogout
        cookie = ''
      })
      authApiMock.login.mockImplementation(async () => {
        cookie = 'principal-2'
        return { id: 'session-2' }
      })
      await renderProbe()
      const buttons = Array.from(container.querySelectorAll('button'))
      await act(async () => {
        buttons.find((item) => item.textContent === 'Log out')?.click()
        buttons.find((item) => item.textContent === 'Log in')?.click()
      })
      expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
      expect(authApiMock.login).not.toHaveBeenCalled()
      await act(async () => {
        if (result === 'success') finishLogout()
        else failLogout(new Error('network unavailable'))
        await pendingLogout.catch(() => undefined)
      })
      await flushUi()
      expect(authApiMock.login).toHaveBeenCalledTimes(1)
      expect(cookie).toBe('principal-2')
      expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('yes')
    },
  )

  it('drops the signed-in identity once, however many requests report a dead session', async () => {
    authApiMock.resolveSession.mockResolvedValueOnce(makeSession())
    await renderProbe()
    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('yes')

    // The identity endpoint names nobody: the session really is gone.
    authApiMock.resolveSession.mockResolvedValue(guestSession())
    await act(async () => {
      // Several in-flight requests come back 401 at once.
      const epoch = currentSessionEpoch()
      for (let index = 0; index < 5; index += 1) reportUnauthorizedResponse(401, epoch)
    })
    await flushUi()

    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
    expect(container.querySelector('[data-testid="session-expired"]')?.textContent).toBe('yes')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('none')
  })

  it('keeps the reader signed in when an optional request is denied', async () => {
    // The reported defect: the document screen's optional workspace cost
    // request answered 401 while this reader's own session was alive, and the
    // SPA went to /login. A denied operation is not a dead session.
    authApiMock.resolveSession.mockResolvedValue(makeSession())
    await renderProbe()
    const authenticated = () =>
      container.querySelector('[data-testid="authenticated"]')?.textContent
    const activeLibrary = () =>
      container.querySelector('[data-testid="active-library"]')?.textContent
    expect(authenticated()).toBe('yes')
    const libraryBefore = activeLibrary()

    await act(async () => {
      reportUnauthorizedResponse(401, currentSessionEpoch())
    })
    await flushUi()

    expect(authenticated()).toBe('yes')
    expect(container.querySelector('[data-testid="session-expired"]')?.textContent).toBe('no')
    expect(activeLibrary()).toBe(libraryBefore)
  })

  it('clears the previous principal when the identity endpoint names another one', async () => {
    authApiMock.resolveSession.mockResolvedValueOnce(makeSession({ principalId: 'principal-1' }))
    await renderProbe()
    queryClient.setQueryData(['library', 'snapshot'], { owner: 'principal-1' })

    // The browser signed in as someone else while this shell still showed the
    // previous reader. Nothing cached for them may survive the boundary.
    authApiMock.resolveSession.mockResolvedValue(makeSession({ principalId: 'principal-2' }))
    await act(async () => {
      reportUnauthorizedResponse(401, currentSessionEpoch())
    })
    await flushUi()

    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
    expect(container.querySelector('[data-testid="session-expired"]')?.textContent).toBe('yes')
    expect(queryClient.getQueryData(['library', 'snapshot'])).toBeUndefined()
  })

  it('keeps a running session check when a same-principal scope refresh lands', async () => {
    // A scope refresh re-applies the same person's session. It may not cancel
    // the identity check a denied request already started, nor start a second
    // one: the check still has to decide the session.
    const check = deferred<SessionAnswer>()
    let checksStarted = 0
    // Only the session lifecycle passes request options to this read; the
    // shell's scope reads pass a selection alone.
    authApiMock.resolveSession.mockImplementation((selection = {}, options) => {
      if (!options) return Promise.resolve(makeSession(selection))
      checksStarted += 1
      return check.promise
    })

    await renderProbe()
    const authenticated = () =>
      container.querySelector('[data-testid="authenticated"]')?.textContent

    // An optional request is denied; its identity check is running.
    await act(async () => {
      reportUnauthorizedResponse(401, currentSessionEpoch())
    })
    expect(checksStarted).toBe(1)

    // A scope refresh for the same person completes while that check runs.
    await act(async () => {
      clickButton('Open QG library')
    })
    await flushUi()
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-2')

    // Another 401 shares the running check instead of starting a second one.
    await act(async () => {
      reportUnauthorizedResponse(401, currentSessionEpoch())
    })
    await flushUi()
    expect(checksStarted).toBe(1)

    // And the check's own answer still decides the session.
    await act(async () => {
      check.resolve(guestSession())
    })
    await flushUi()

    expect(authenticated()).toBe('no')
    expect(container.querySelector('[data-testid="session-expired"]')?.textContent).toBe('yes')
  })

  it.each(['expiry', 'sign-out'] as const)(
    'does not apply a scope refresh that outlived %s',
    async (transition) => {
      // The refresh asked the server for a scope under the previous session. By
      // the time it answers, that session is gone: nothing it carries may
      // rebuild the shell for the person who left.
      const stale = deferred<SessionAnswer>()
      let refreshing = false
      // Only the session lifecycle passes request options to this read; the
      // shell's scope reads pass a selection alone.
      authApiMock.resolveSession.mockImplementation((selection = {}, options) => {
        if (options) return Promise.resolve(guestSession())
        return refreshing ? stale.promise : Promise.resolve(makeSession(selection))
      })
      authApiMock.logout.mockResolvedValue(undefined)

      await renderProbe()
      const authenticated = () =>
        container.querySelector('[data-testid="authenticated"]')?.textContent
      expect(authenticated()).toBe('yes')

      refreshing = true
      await act(async () => {
        clickButton('Open QG library')
      })
      await flushUi()

      if (transition === 'expiry') {
        await act(async () => {
          reportUnauthorizedResponse(401, currentSessionEpoch())
        })
      } else {
        await act(async () => {
          clickButton('Log out')
        })
      }
      await flushUi()
      expect(authenticated()).toBe('no')

      refreshing = false
      await act(async () => {
        stale.resolve(makeSession())
      })
      await flushUi()

      expect(authenticated()).toBe('no')
      expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('none')
      expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toBe('')
    },
  )

  it('does not restore a session from an answer read before a guest answer', async () => {
    // Two scope resolves are outstanding under the same identity. The first
    // answers "nobody" and the shell becomes guest; the second still holds the
    // previous principal. Because a guest answer is an identity boundary too,
    // the older authenticated answer cannot apply in the unchanged epoch and
    // bring that session back.
    const mounted = makeSession()
    mounted.shellBootstrap.libraries = []
    const answeredGuest = deferred<SessionAnswer>()
    const stillAuthenticated = deferred<SessionAnswer>()
    const queue: Array<SessionAnswer | Promise<SessionAnswer>> = [
      mounted,
      answeredGuest.promise,
      stillAuthenticated.promise,
    ]
    const pinned: unknown[] = []
    authApiMock.resolveSession.mockImplementation((selection = {}) => {
      if (selection.activeWorkspaceId || selection.activeLibraryId) pinned.push(selection)
      return Promise.resolve(queue.shift() ?? makeSession())
    })

    await renderProbe()
    const authenticated = () =>
      container.querySelector('[data-testid="authenticated"]')?.textContent
    expect(authenticated()).toBe('yes')

    // Two scope switches in a row, both reading under the same identity.
    await act(async () => {
      clickButton('Quality Gates')
    })
    await flushUi()
    await act(async () => {
      clickButton('Default workspace')
    })
    await flushUi()

    await act(async () => {
      answeredGuest.resolve(guestSession())
    })
    await flushUi()
    expect(authenticated()).toBe('no')

    await act(async () => {
      stillAuthenticated.resolve(makeSession({ activeWorkspaceId: 'ws-qg' }))
    })
    await flushUi()

    expect(authenticated()).toBe('no')
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('none')
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toBe('')
    // Its stored selection was never pinned into a second request.
    expect(pinned).toEqual([])
  })

  it('keeps the workspace chosen last when an earlier pinned read answers afterwards', async () => {
    // One signed-in person: X is not loaded, so its switch dispatches a pinned
    // read; then Y, equally unloaded, is chosen. Y's sample lands, and only then
    // does X's response arrive. X no longer owns the selection, so neither its
    // sample nor its workspace may take the shell back.
    const mounted = unloadedSession()
    const unpinnedX = deferred<SessionAnswer>()
    const pinnedX = deferred<SessionAnswer>()
    const unpinnedY = deferred<SessionAnswer>()
    const pinnedY = deferred<SessionAnswer>()
    const queue: Array<SessionAnswer | Promise<SessionAnswer>> = [
      mounted,
      unpinnedX.promise,
      pinnedX.promise,
      unpinnedY.promise,
      pinnedY.promise,
    ]
    const pinnedSelections: Array<Record<string, unknown>> = []
    authApiMock.resolveSession.mockImplementation((selection = {}) => {
      if (selection.activeWorkspaceId || selection.activeLibraryId) pinnedSelections.push(selection)
      return Promise.resolve(queue.shift() ?? makeSession())
    })
    // A stale sample that names a library the shell cannot place must not start
    // a resolution for it; keep that read pending instead of failing.
    catalogMock.getCatalogLibrary.mockReturnValue(new Promise(() => {}))

    await renderProbe()
    const activeWorkspace = () =>
      container.querySelector('[data-testid="active-workspace"]')?.textContent
    const picker = () => container.querySelector('[data-testid="visible-libraries"]')?.textContent
    expect(activeWorkspace()).toBe('ws-default')

    await act(async () => {
      clickButton('Quality Gates')
    })
    await act(async () => {
      unpinnedX.resolve(makeSession())
    })
    await flushUi()
    expect(pinnedSelections).toEqual([{ activeWorkspaceId: 'ws-qg' }])

    await act(async () => {
      clickButton('Archive')
    })
    await act(async () => {
      unpinnedY.resolve(makeSession())
    })
    await flushUi()
    expect(pinnedSelections).toEqual([
      { activeWorkspaceId: 'ws-qg' },
      { activeWorkspaceId: 'ws-archive' },
    ])

    await act(async () => {
      pinnedY.resolve(sessionInWorkspace('ws-archive', 'lib-archive-1'))
    })
    await flushUi()
    expect(activeWorkspace()).toBe('ws-archive')
    expect(picker()).toBe('lib-archive-1')

    await act(async () => {
      pinnedX.resolve(sessionInWorkspace('ws-qg', 'lib-qg-1'))
    })
    await flushUi()

    expect(activeWorkspace()).toBe('ws-archive')
    expect(picker()).toBe('lib-archive-1')
  })

  it('keeps the workspace chosen last when the earlier pinned read answers first', async () => {
    // The same two pinned reads, completed in the other order: X answers while
    // Y's sample is still on its way. The shell must stay on Y and wait for Y's
    // sample instead of showing X's.
    const mounted = unloadedSession()
    const unpinnedX = deferred<SessionAnswer>()
    const pinnedX = deferred<SessionAnswer>()
    const unpinnedY = deferred<SessionAnswer>()
    const pinnedY = deferred<SessionAnswer>()
    const queue: Array<SessionAnswer | Promise<SessionAnswer>> = [
      mounted,
      unpinnedX.promise,
      pinnedX.promise,
      unpinnedY.promise,
      pinnedY.promise,
    ]
    authApiMock.resolveSession.mockImplementation(() => Promise.resolve(queue.shift()!))

    await renderProbe()
    const activeWorkspace = () =>
      container.querySelector('[data-testid="active-workspace"]')?.textContent
    const picker = () => container.querySelector('[data-testid="visible-libraries"]')?.textContent

    await act(async () => {
      clickButton('Quality Gates')
    })
    await act(async () => {
      unpinnedX.resolve(makeSession())
    })
    await flushUi()
    await act(async () => {
      clickButton('Archive')
    })
    await act(async () => {
      unpinnedY.resolve(makeSession())
    })
    await flushUi()

    await act(async () => {
      pinnedX.resolve(sessionInWorkspace('ws-qg', 'lib-qg-1'))
    })
    await flushUi()
    expect(activeWorkspace()).toBe('ws-archive')
    expect(picker()).toBe('')

    await act(async () => {
      pinnedY.resolve(sessionInWorkspace('ws-archive', 'lib-archive-1'))
    })
    await flushUi()
    expect(activeWorkspace()).toBe('ws-archive')
    expect(picker()).toBe('lib-archive-1')
  })

  it('does not follow up for a stored selection the person already left', async () => {
    // X's first answer arrives after the switch to Y. The read no longer owns the
    // selection, so it must not pin X's stored selection into a second request.
    const mounted = unloadedSession()
    const unpinnedX = deferred<SessionAnswer>()
    const unpinnedY = deferred<SessionAnswer>()
    const pinnedY = deferred<SessionAnswer>()
    const queue: Array<SessionAnswer | Promise<SessionAnswer>> = [
      mounted,
      unpinnedX.promise,
      unpinnedY.promise,
      pinnedY.promise,
    ]
    const pinnedSelections: Array<Record<string, unknown>> = []
    authApiMock.resolveSession.mockImplementation((selection = {}) => {
      if (selection.activeWorkspaceId || selection.activeLibraryId) pinnedSelections.push(selection)
      return Promise.resolve(queue.shift() ?? makeSession())
    })

    await renderProbe()
    const activeWorkspace = () =>
      container.querySelector('[data-testid="active-workspace"]')?.textContent
    const picker = () => container.querySelector('[data-testid="visible-libraries"]')?.textContent

    await act(async () => {
      clickButton('Quality Gates')
    })
    await act(async () => {
      clickButton('Archive')
    })
    await act(async () => {
      unpinnedX.resolve(makeSession())
    })
    await flushUi()

    expect(pinnedSelections).toEqual([])
    expect(activeWorkspace()).toBe('ws-archive')
    expect(picker()).toBe('')

    await act(async () => {
      unpinnedY.resolve(makeSession())
    })
    await flushUi()
    await act(async () => {
      pinnedY.resolve(sessionInWorkspace('ws-archive', 'lib-archive-1'))
    })
    await flushUi()

    expect(pinnedSelections).toEqual([{ activeWorkspaceId: 'ws-archive' }])
    expect(activeWorkspace()).toBe('ws-archive')
    expect(picker()).toBe('lib-archive-1')
  })

  it('does not report the earlier selection failure over the one chosen since', async () => {
    const mounted = unloadedSession()
    const unpinnedX = deferred<SessionAnswer>()
    const unpinnedY = deferred<SessionAnswer>()
    const queue: Array<SessionAnswer | Promise<SessionAnswer>> = [
      mounted,
      unpinnedX.promise,
      unpinnedY.promise,
    ]
    authApiMock.resolveSession.mockImplementation(() => Promise.resolve(queue.shift()!))

    await renderProbe()
    const sessionError = () => container.querySelector('[data-testid="session-error"]')?.textContent

    await act(async () => {
      clickButton('Quality Gates')
    })
    await act(async () => {
      clickButton('Archive')
    })

    // X's read fails after the person moved to Y: not Y's error.
    await act(async () => {
      unpinnedX.reject(new Error('X scope failed'))
    })
    await flushUi()
    expect(sessionError()).toBe('none')

    // A current failure still reaches the shell.
    await act(async () => {
      unpinnedY.reject(new Error('Y scope failed'))
    })
    await flushUi()
    expect(sessionError()).toBe('Y scope failed')
  })

  it('ignores a failure from an earlier visit to the same workspace', async () => {
    const firstVisit = deferred<SessionAnswer>()
    const archive = deferred<SessionAnswer>()
    authApiMock.resolveSession
      .mockResolvedValueOnce(unloadedSession())
      .mockReturnValueOnce(firstVisit.promise)
      .mockReturnValueOnce(archive.promise)
      .mockResolvedValue(sessionInWorkspace('ws-qg', 'lib-qg-1'))
    await renderProbe()
    for (const workspace of ['Quality Gates', 'Archive', 'Quality Gates']) {
      await act(async () => clickButton(workspace))
    }
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toBe(
      'lib-qg-1',
    )
    await act(async () => firstVisit.reject(new Error('previous visit failed')))
    expect(container.querySelector('[data-testid="session-error"]')?.textContent).toBe('none')
  })

  it('leaves an unresolved library behind when the user selects a workspace', async () => {
    const library = deferred<ReturnType<typeof catalogLibrary>>()
    catalogMock.getCatalogLibrary.mockReturnValue(library.promise)
    authApiMock.resolveSession
      .mockResolvedValueOnce(unloadedSession())
      .mockResolvedValue(sessionInWorkspace('ws-archive', 'lib-archive-1'))
    await renderProbe()
    await act(async () => clickButton('Open library from another workspace'))
    await act(async () => clickButton('Archive'))
    await act(async () => library.resolve(catalogLibrary('lib-elsewhere', 'ws-qg')))
    expect(catalogMock.getCatalogLibrary).toHaveBeenCalledTimes(1)
    expect(storedScope()).toEqual({ workspaceId: 'ws-archive', libraryId: 'lib-archive-1' })
  })

  it('shows no shell scope for an answer that names no identity', async () => {
    const anonymous = { ...makeSession(), mode: 'guest' as const, me: null, session: null }
    authApiMock.resolveSession.mockResolvedValue(anonymous)

    await renderProbe()

    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('none')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('none')
    expect(container.querySelector('[data-testid="visible-libraries"]')?.textContent).toBe('')
  })

  it('does not sign in from an attempt that a sign-out overtook', async () => {
    // The shell is guest and a sign-in is in flight when a sign-out lands. The
    // sign-out must invalidate the attempt even though nobody was signed in.
    const attempt = deferred<SessionAnswer>()
    let reads = 0
    authApiMock.resolveSession.mockImplementation(() => {
      reads += 1
      return reads === 1 ? Promise.resolve(guestSession()) : attempt.promise
    })
    authApiMock.login.mockResolvedValue({ id: 'session-2' })
    authApiMock.logout.mockResolvedValue(undefined)

    await renderProbe()
    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')

    await act(async () => {
      clickButton('Log in')
    })
    await flushUi()
    await act(async () => {
      clickButton('Log out')
    })
    await flushUi()

    await act(async () => {
      attempt.resolve(makeSession())
    })
    await flushUi()

    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
  })

  it('does not report a scope failure that belongs to the session it replaced', async () => {
    const refresh = deferred<SessionAnswer>()
    let refreshing = false
    authApiMock.resolveSession.mockImplementation((selection = {}, options) => {
      if (options) return Promise.resolve(guestSession())
      return refreshing ? refresh.promise : Promise.resolve(makeSession(selection))
    })
    authApiMock.logout.mockResolvedValue(undefined)

    await renderProbe()
    const sessionError = () => container.querySelector('[data-testid="session-error"]')?.textContent

    refreshing = true
    await act(async () => {
      clickButton('Open QG library')
    })
    await flushUi()

    // The session ends while that refresh is still in flight.
    await act(async () => {
      clickButton('Log out')
    })
    await flushUi()

    await act(async () => {
      refresh.reject(new Error('network down'))
    })
    await flushUi()

    // Its failure belongs to the session that is gone, not to the next one.
    expect(sessionError()).toBe('none')
    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
  })

  it('does not sign the shell back in from an answer that outlived a sign-out', async () => {
    // The very first session resolve can outlive a sign-out the person made
    // while it was running. Its answer belongs to the session that just ended.
    const initial = deferred<SessionAnswer>()
    authApiMock.resolveSession.mockReturnValue(initial.promise)
    authApiMock.logout.mockResolvedValue(undefined)

    await renderProbe()

    await act(async () => {
      clickButton('Log out')
    })
    await flushUi()

    await act(async () => {
      initial.resolve(makeSession())
    })
    await flushUi()

    expect(container.querySelector('[data-testid="authenticated"]')?.textContent).toBe('no')
    expect(container.querySelector('[data-testid="session-expired"]')?.textContent).toBe('no')
  })

  it('does not raise an expiry banner for a 401 after the user signed out', async () => {
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )
    authApiMock.logout.mockResolvedValue(undefined)

    await renderProbe()
    const logOutButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Log out',
    )
    await act(async () => {
      logOutButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
      await Promise.resolve()
    })
    await flushUi()

    await act(async () => {
      reportUnauthorizedResponse(401, currentSessionEpoch())
    })

    expect(container.querySelector('[data-testid="session-expired"]')?.textContent).toBe('no')
    // The sign-out was deliberate, so no identity confirmation runs either.
    expect(authApiMock.resolveSession).toHaveBeenCalledOnce()
  })

  it('does not hand one principal the library another principal selected', async () => {
    // The regression: the browser holds principal-1's scope and principal-2
    // signs in on the same machine. Nothing principal-1 chose may steer what
    // principal-2 sees, and no request may carry principal-1's library id.
    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-qg-2' })
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession({ ...selection, principalId: 'principal-2' })),
    )

    await renderProbe()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe(
      'ws-default',
    )
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-default',
    )
    for (const [selection] of authApiMock.resolveSession.mock.calls) {
      expect(selection?.activeLibraryId).not.toBe('lib-qg-2')
    }
    // principal-1's own preference survives untouched, ready for their return.
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-qg-2' })
  })

  it('keeps each principal on their own remembered library', async () => {
    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-qg-2' })
    localStorage.setItem(
      'ironrag.v1.scope.principal-2',
      JSON.stringify({ workspaceId: 'ws-qg', libraryId: 'lib-agent-missing' }),
    )
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession({ ...selection, principalId: 'principal-2' })),
    )

    await renderProbe()

    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-agent-missing',
    )
  })

  it('restores a library the bounded bootstrap sample does not carry', async () => {
    // A library picked through the full-catalog search can sit outside the
    // sample the shell ships. The first, hint-free resolve cannot name it, so
    // the app must ask again with it pinned instead of silently dropping it.
    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-agent-missing' })
    authApiMock.resolveSession.mockImplementation((selection = {}) => {
      const session = makeSession(selection)
      session.shellBootstrap.libraries = session.shellBootstrap.libraries.filter(
        (library) => library.workspaceId !== 'ws-qg' || library.id === selection.activeLibraryId,
      )
      return Promise.resolve(session)
    })

    await renderProbe()

    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe(
      'lib-agent-missing',
    )
  })

  it('falls back to an available library when the remembered one is gone', async () => {
    storeScope({ workspaceId: 'ws-qg', libraryId: 'lib-deleted' })
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )
    // "Gone" has to be established by the server. Absence from the bootstrap
    // sample says nothing: on a large workspace the sample holds almost none
    // of the libraries that do exist.
    catalogMock.getCatalogLibrary.mockRejectedValue(new ApiError(404, { error: 'not_found' }))

    await renderProbe()
    await flushUi()

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('ws-qg')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-1')
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-qg-1' })
  })

  it('selects a matching workspace and library only when both ids are valid', async () => {
    authApiMock.resolveSession.mockImplementation((selection = {}) =>
      Promise.resolve(makeSession(selection)),
    )

    await renderProbe()

    const openLibraryButton = Array.from(container.querySelectorAll('button')).find(
      (button) => button.textContent === 'Open QG library',
    )
    await act(async () => {
      openLibraryButton?.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    })

    expect(container.querySelector('[data-testid="active-workspace"]')?.textContent).toBe('ws-qg')
    expect(container.querySelector('[data-testid="active-library"]')?.textContent).toBe('lib-qg-2')
    expect(storedScope()).toEqual({ workspaceId: 'ws-qg', libraryId: 'lib-qg-2' })
  })
})
