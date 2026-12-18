import { expect, type Page, type TestInfo } from '@playwright/test'
import { sessionPrincipalId, type SessionResolveResponse } from '../src/shared/api/auth'
import type { QuerySessionListResponse } from '../src/shared/api/generated'
import { readCreatedSession } from '../src/shared/api/querySession'
import { scopePreferenceKey } from '../src/shared/lib/scopePreference'

export async function configureScope(page: Page, workspaceId?: string, libraryId?: string) {
  if (!workspaceId && !libraryId) return
  if (!workspaceId || !libraryId) throw new Error('Both workspace and library are required')

  const response = await page.request.get('/v1/iam/context', {
    params: { activeWorkspaceId: workspaceId, activeLibraryId: libraryId },
  })
  expect(response.ok()).toBe(true)
  const session: SessionResolveResponse = await response.json()
  const principalId = sessionPrincipalId(session)
  if (!principalId) throw new Error('Cannot configure scope without an authenticated principal')
  expect(session.shellBootstrap?.activeWorkspaceId).toBe(workspaceId)
  expect(session.shellBootstrap?.activeLibraryId).toBe(libraryId)
  await page.addInitScript(
    ({ origin, key, scope }) => {
      if (location.origin === origin) localStorage.setItem(key, JSON.stringify(scope))
    },
    {
      origin: new URL(response.url()).origin,
      key: scopePreferenceKey(principalId),
      scope: { workspaceId, libraryId },
    },
  )
}

export async function openLibraryPage(page: Page, path: string, libraryId?: string) {
  const [response] = await Promise.all([
    page.waitForResponse((response) => {
      const { pathname, searchParams } = new URL(response.url())
      const method = response.request().method()
      if (!libraryId) return method === 'GET' && pathname === '/v1/iam/context'
      if (path === '/graph') {
        return (
          method === 'POST' &&
          pathname === `/v1/knowledge/libraries/${libraryId}/graph/preparations`
        )
      }
      if (method !== 'GET') return false
      if (path === '/documents') return pathname === `/v1/content/libraries/${libraryId}/documents`
      if (path === '/dashboard') return pathname === `/v1/ops/libraries/${libraryId}/dashboard`
      if (path === '/assistant') return pathname === `/v1/query/libraries/${libraryId}/sessions`
      if (searchParams.get('libraryId') !== libraryId) return false
      if (path === '/admin/queue') return pathname === '/v1/ingest/queue'
      return path.startsWith('/admin/ai?') && pathname === '/v1/ai/accounts'
    }),
    page.goto(path, { waitUntil: 'domcontentloaded' }),
  ])
  expect(response.ok()).toBe(true)
  if (libraryId && path === '/assistant') {
    const sessions: QuerySessionListResponse = await response.json()
    expect(Array.isArray(sessions.items)).toBe(true)
    expect(sessions.items.every((session) => session.libraryId === libraryId)).toBe(true)
    return sessions.items
  }
}

export function requireSingleAssistantRun({ project, retry, repeatEachIndex }: TestInfo) {
  if (project.retries !== 0 || project.repeatEach !== 1 || retry !== 0 || repeatEachIndex !== 0) {
    throw new Error('The live assistant accepts only --retries=0 --repeat-each=1')
  }
}

export async function guardAssistantTurn(
  page: Page,
  workspaceId: string,
  libraryId: string,
  question: string,
  previous: QuerySessionListResponse['items'],
) {
  const origin = new URL(page.url()).origin
  const created = page
    .waitForResponse(
      (response) =>
        response.request().method() === 'POST' &&
        response.url() === `${origin}/v1/query/libraries/${libraryId}/sessions`,
    )
    .then(async (response) => {
      const session = readCreatedSession(
        response.status(),
        await response.json(),
        workspaceId,
        libraryId,
      )
      expect(previous.some((item) => item.id === session.id)).toBe(false)
      return `${origin}/v1/query/sessions/${session.id}/turns`
    })

  let attempts = 0
  const isTurn = (url: URL) => /^\/v1\/query\/sessions\/[^/]+\/turns\/?$/.test(url.pathname)
  await page.route(isTurn, async (route) => {
    const request = route.request()
    if (request.method() !== 'POST') return route.fallback()
    // Reserve the only attempt before awaiting the session response.
    if (++attempts !== 1) return route.abort()
    const target = await created.catch(() => null)
    if (
      request.url() !== target ||
      request.postData() !== JSON.stringify({ contentText: question })
    ) {
      return route.abort()
    }
    return route.fallback()
  })
  return {
    created,
    waitForTurn: () =>
      page.waitForResponse(
        (response) => response.request().method() === 'POST' && isTurn(new URL(response.url())),
        { timeout: 30_000 },
      ),
    assertSingleTurn: () => expect(attempts).toBe(1),
  }
}
