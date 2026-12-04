import { expect, type Page, type Request } from '@playwright/test'

import type { BrowserMockConfig } from '../../src/shared/api/mocks/e2e'

type BrowserIssueLog = {
  assertClean: () => Promise<void>
}

export function watchBrowserIssues(
  page: Page,
  { readOnly = false }: { readOnly?: boolean } = {},
): BrowserIssueLog {
  const issues: string[] = []

  if (readOnly) {
    page.on('request', (request) => {
      const path = new URL(request.url()).pathname
      if (path.startsWith('/v1/') && !['GET', 'HEAD'].includes(request.method())) {
        issues.push(`write: ${request.method()} ${path}`)
      }
    })
  }
  page.on('console', (message) => {
    if (message.type() === 'error') issues.push(`console: ${message.text()}`)
  })
  page.on('pageerror', (error) => issues.push(`page: ${error.message}`))
  page.on('requestfailed', (request) => {
    // Reloads and TanStack scope cancellation intentionally abort in-flight
    // GETs. Other transport failures (including unknown ones) remain errors.
    const errorText = request.failure()?.errorText ?? ''
    if (request.method() === 'GET' && errorText === 'net::ERR_ABORTED') return
    if (new URL(request.url()).pathname.startsWith('/v1/')) {
      issues.push(`request: ${request.method()} ${request.url()} ${errorText}`)
    }
  })
  page.on('response', (response) => {
    if (new URL(response.url()).pathname.startsWith('/v1/') && response.status() >= 400) {
      issues.push(`response: ${response.status()} ${response.request().method()} ${response.url()}`)
    }
  })

  return {
    async assertClean() {
      // Let query observers, route transitions, and deferred imports settle so
      // late API/console failures cannot escape an assertion made immediately
      // after the visible UI first appears.
      await page.waitForTimeout(300)
      expect(issues).toEqual([])
    },
  }
}

export async function openMockedApp(page: Page, path: string, config: BrowserMockConfig) {
  await page.addInitScript((mockConfig) => {
    window.__IRONRAG_E2E_MOCKS__ = mockConfig
  }, config)

  const separator = path.includes('?') ? '&' : '?'
  await page.goto(`${path}${separator}mocks=1`)
  // Bootstrap uses the test deadline, not the shorter DOM assertion budget.
  const ready = await page.waitForFunction(() => window.__IRONRAG_MSW_READY__ === true)
  await ready.dispose()
}

export async function selectAssistantConversation(page: Page, title: string) {
  await page.getByRole('button', { name: 'History', exact: true }).click()
  const history = page.getByRole('dialog', { name: 'History', exact: true })
  await history.getByRole('button', { name: title, exact: true }).click()
  await expect(history).toBeHidden()
}

export async function waitForRouteData(
  page: Page,
  navigate: () => Promise<unknown>,
  matches: (url: URL) => boolean,
) {
  let navigated = false
  const requests = new Set<Request>()
  const trackRequest = (request: Request) => {
    if (request.isNavigationRequest() && request.frame() === page.mainFrame()) navigated = true
    if (navigated) requests.add(request)
  }
  page.on('request', trackRequest)
  const response = page.waitForResponse((response) => {
    const request = response.request()
    return (
      requests.has(request) &&
      request.method() === 'GET' &&
      response.ok() &&
      matches(new URL(response.url()))
    )
  })
  try {
    const [, ready] = await Promise.all([navigate(), response])
    return new URL(ready.url())
  } finally {
    page.off('request', trackRequest)
  }
}

export async function loadDocumentGrid(
  page: Page,
  path: string,
  navigate: (path: string) => Promise<unknown>,
  indexing: string | null = null,
) {
  const pageSize = new URL(path, 'http://localhost').searchParams.get('pageSize') ?? '50'
  return waitForRouteData(
    page,
    () => navigate(path),
    (url) =>
      /^\/v1\/content\/libraries\/[^/]+\/documents$/.test(url.pathname) &&
      url.searchParams.get('limit') === pageSize &&
      url.searchParams.get('indexing') === indexing,
  )
}
