import { expect, type Locator, type Page, type Request } from '@playwright/test'

import type { BrowserMockConfig } from '../../src/shared/api/mocks/e2e'

export function contrast(a: string, b: string) {
  const luminance = (color: string) => {
    // CSS minification can shorten #ffffff to #fff.
    const rgb = color.replace(/^#([\da-f])([\da-f])([\da-f])$/i, '#$1$1$2$2$3$3')
    const channels = color.startsWith('#')
      ? /^#([\da-f]{2})([\da-f]{2})([\da-f]{2})$/i
          .exec(rgb)
          ?.slice(1)
          .map((channel) => parseInt(channel, 16))
      : color.match(/[\d.]+/g)?.map(Number)
    if (!channels || channels.length !== 3) throw new Error(`Expected opaque RGB: ${color}`)
    const linear = channels.map((channel) => {
      const s = channel / 255
      return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
    })
    return 0.2126 * linear[0]! + 0.7152 * linear[1]! + 0.0722 * linear[2]!
  }
  const values = [luminance(a), luminance(b)].sort((x, y) => y - x)
  return (values[0]! + 0.05) / (values[1]! + 0.05)
}

export async function chooseOption(trigger: Locator, name: string) {
  await trigger.click()
  await trigger.page().getByRole('option', { name, exact: true }).click()
  await expect(trigger).toHaveText(name)
}

export async function failDeletes(page: Page, path: string, attempts: number[]) {
  await page.addInitScript(
    ({ path, attempts }) => {
      const fetch = window.fetch.bind(window)
      let attempt = 0
      window.fetch = (input, init) => {
        const request = input instanceof Request ? input : new Request(input, init)
        if (request.method === 'DELETE' && new URL(request.url).pathname === path) {
          if (attempts.includes(++attempt))
            return Promise.reject(new TypeError('Network unavailable'))
        }
        return fetch(input, init)
      }
    },
    { path, attempts },
  )
}

export async function expectSelectToFit(trigger: Locator) {
  const value = trigger.locator('[data-slot="select-value"]')
  await expect(value).toBeVisible()
  const metrics = await value.evaluate((label) => {
    const field = label.parentElement!
    return {
      labelOverflow: label.scrollWidth - label.clientWidth,
      fieldOverflow: field.scrollWidth - field.clientWidth,
      heightOverflow: label.scrollHeight - label.clientHeight,
    }
  })
  expect(metrics).toEqual({ labelOverflow: 0, fieldOverflow: 0, heightOverflow: 0 })
}

type BrowserIssueLog = {
  assertClean: () => Promise<void>
}

export function watchBrowserIssues(
  page: Page,
  {
    readOnly = false,
    failOnAbortedGet = false,
  }: { readOnly?: boolean; failOnAbortedGet?: boolean } = {},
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
    if (!failOnAbortedGet && request.method() === 'GET' && errorText === 'net::ERR_ABORTED') return
    const path = new URL(request.url()).pathname
    if (path === '/v1' || path.startsWith('/v1/')) {
      issues.push(`request: ${request.method()} ${path} ${errorText}`)
    }
  })
  page.on('response', (response) => {
    const path = new URL(response.url()).pathname
    if ((path === '/v1' || path.startsWith('/v1/')) && response.status() >= 400) {
      issues.push(`response: ${response.status()} ${response.request().method()} ${path}`)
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
  const navigate = async () => {
    await page.goto(`${path}${separator}mocks=1`)
    // Bootstrap uses the test deadline, not the shorter DOM assertion budget.
    const ready = await page.waitForFunction(() => window.__IRONRAG_MSW_READY__ === true)
    await ready.dispose()
  }
  if (!config.authenticated) {
    await navigate()
    return
  }
  // An authenticated shell stays on its loading state until the session read
  // answers, so wait for that route data; an anonymous or non-rendering page
  // never makes the request.
  await waitForRouteData(page, navigate, (url) => url.pathname === '/v1/iam/context')
}

export async function selectAssistantConversation(page: Page, title: string) {
  await page.getByRole('button', { name: 'History', exact: true }).click()
  const history = page.getByRole('dialog', { name: 'History', exact: true })
  await history.getByRole('button', { name: title, exact: true }).click()
  await expect(history).toBeHidden()
}

export function completedAssistantReply(page: Page) {
  return page
    .locator('.message-list .message--assistant')
    .filter({ has: page.getByRole('button', { name: /^(Copy message|Копировать сообщение)$/ }) })
    .locator('.message-text')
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
  const params = new URL(path, 'http://localhost').searchParams
  const pageSize = params.get('pageSize') ?? '50'
  const snapshot = params.get('snapshotAt')
  // The unpinned read only sets the clock. Rows mount on the pinned response.
  return waitForRouteData(
    page,
    () => navigate(path),
    (url) =>
      /^\/v1\/content\/libraries\/[^/]+\/documents$/.test(url.pathname) &&
      url.searchParams.get('limit') === pageSize &&
      url.searchParams.get('indexing') === indexing &&
      (snapshot
        ? url.searchParams.get('snapshotAt') === snapshot
        : !!url.searchParams.get('snapshotAt')),
  )
}

export function openLibraryBindings(page: Page, config: BrowserMockConfig) {
  return waitForRouteData(
    page,
    () => openMockedApp(page, '/admin/ai?scope=library&section=bindings', config),
    (url) => url.pathname === '/v1/ai/bindings' && url.searchParams.get('scopeKind') === 'library',
  )
}

export function openInstanceCatalog(page: Page, config: BrowserMockConfig) {
  return waitForRouteData(
    page,
    () => openMockedApp(page, '/admin/ai?scope=instance&section=catalog', config),
    (url) => url.pathname === '/v1/ai/models',
  )
}
