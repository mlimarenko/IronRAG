import { expect, test } from '@playwright/test'

import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { shellViewerFixture } from '../../src/shared/api/mocks/fixtures/iam-session-resolve'
import opsLibraryDashboard from '../../src/shared/api/mocks/fixtures/ops-library-dashboard'
import { loadDocumentGrid, openMockedApp, watchBrowserIssues } from './mock-app'

const dashboardRequest = '**/v1/ops/libraries/*/dashboard'

for (const { status, locale, theme, width, title, refresh, afterFirstRead } of [
  {
    status: 401,
    locale: 'ru',
    theme: 'dark',
    width: 320,
    title: 'Нет доступа к сводке',
    refresh: 'Обновить',
    afterFirstRead: false,
  },
  {
    status: 403,
    locale: 'en',
    theme: 'light',
    width: 1440,
    title: 'You don’t have access to this dashboard',
    refresh: 'Refresh',
    afterFirstRead: true,
  },
] as const) {
  test(`dashboard stops automatic requests after ${status}`, async ({ page }, testInfo) => {
    const libraryId = 'library-demo-1'
    const deniedPath = `/v1/ops/libraries/${libraryId}/dashboard`
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(error.message))
    page.on('console', (message) => {
      if (
        message.type() === 'error' &&
        !(
          message.location().url.endsWith(deniedPath) &&
          message.text().includes(`status of ${status}`)
        )
      )
        errors.push(message.text())
    })
    await page.setViewportSize({ width, height: 844 })
    await page.addInitScript(
      ({ locale, theme }) => {
        localStorage.setItem('ironrag.v1.locale', locale)
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      },
      { locale, theme },
    )
    const deniedResponse = page.waitForResponse(
      (res) => new URL(res.url()).pathname === deniedPath && res.status() === status,
    )
    await openMockedApp(page, '/dashboard', {
      authenticated: true,
      telemetryConsent: 'denied',
      viewer: { ...shellViewerFixture, role: 'viewer', isAdmin: false, accessLabel: 'Viewer' },
      dashboardDenial: { libraryId, status, afterFirstRead },
      libraries: ['Default Library', 'Other Library'].map((displayName, index) =>
        catalogLibrary({
          id: `library-demo-${index + 1}`,
          displayName,
          workspaceId: 'workspace-alpha',
          slug: `library-${index}`,
        }),
      ),
    })

    const main = page.getByRole('main')
    if (afterFirstRead)
      await expect(main.getByRole('button', { name: /^Answer-ready/ })).toBeVisible()
    await deniedResponse
    const notice = main.getByText(title, { exact: true })
    await expect(notice).toBeVisible()

    const repeated = page.waitForRequest(dashboardRequest, { timeout: 5_500 })
    await page.evaluate(() => {
      window.dispatchEvent(new Event('offline'))
      window.dispatchEvent(new Event('online'))
    })
    await expect(repeated).rejects.toThrow(/Timeout/)
    await expect(notice).toBeVisible()
    await expect(main.getByRole('alert')).toHaveCount(0)
    await expect(main.locator('.dashboard-distribution-trigger')).toHaveCount(0)
    await expect(main.getByRole('button', { name: refresh, exact: true })).toHaveCount(0)
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath(`dashboard-denied-${status}.png`) })

    if (afterFirstRead) {
      await page
        .getByRole('banner')
        .getByRole('button', { name: /Default Library$/ })
        .click()
      await page
        .getByRole('dialog')
        .getByRole('option', { name: 'Other Library', exact: true })
        .click()
      await expect(main.getByRole('heading', { name: 'Other Library', level: 1 })).toBeVisible()
      await expect(main.getByRole('button', { name: /^Answer-ready/ })).toBeVisible()
      await expect(notice).toHaveCount(0)
    }
    const ask = main.getByRole('link', {
      name: locale === 'ru' ? 'Задать вопрос' : 'Ask a question',
    })
    await ask.focus()
    await page.keyboard.press('Enter')
    await expect(page).toHaveURL(/\/assistant$/)
    expect(errors).toEqual([])
  })
}

test('dashboard polls only when visible and does not overlap a slow response', async ({ page }) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await openMockedApp(page, '/dashboard', {
    authenticated: true,
    telemetryConsent: 'denied',
    dashboardPollDelayMs: 4_000,
  })
  await expect(page.getByRole('button', { name: /^Answer-ready/ })).toBeVisible()

  await page.evaluate(() => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' })
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await expect(page.waitForRequest(dashboardRequest, { timeout: 3_000 })).rejects.toThrow(/Timeout/)

  const resumed = page.waitForRequest(dashboardRequest)
  await page.evaluate(() => {
    Reflect.deleteProperty(document, 'visibilityState')
    document.dispatchEvent(new Event('visibilitychange'))
  })
  const slowPoll = await resumed
  await expect(page.waitForRequest(dashboardRequest, { timeout: 3_000 })).rejects.toThrow(/Timeout/)
  expect((await slowPoll.response())?.status()).toBe(200)
  await issues.assertClean()
})

test('idle dashboard does not refetch the summary on every paint', async ({ page }) => {
  const requests: string[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.startsWith('/v1/ops/libraries/') && url.pathname.endsWith('/dashboard')) {
      requests.push(request.url())
    }
  })
  await openMockedApp(page, '/dashboard', {
    authenticated: true,
    telemetryConsent: 'denied',
  })
  await expect(page.getByRole('button', { name: /^Answer-ready/ })).toBeVisible()
  const initial = requests.length
  await page.waitForTimeout(3_500)
  expect(requests.length - initial).toBe(0)
})

// Independent page fixtures must not share one browser deadline or mock state.
for (const locale of ['en', 'ru']) {
  for (const theme of ['light', 'dark']) {
    for (const width of [1440, 390]) {
      for (const [bucket, indexing] of [
        ['vectorgap', 'vector_gap'],
        ['graphgap', 'graph_gap'],
        ['graphready', 'graph_ready'],
      ] as const) {
        for (const empty of [true, false]) {
          test(`indexing notices keep explanation and action readable for ${bucket} ${empty ? 'empty' : 'populated'} in ${locale} ${theme} at ${width}px`, async ({
            page,
          }, testInfo) => {
            const issues = watchBrowserIssues(page, { readOnly: true })
            await page.setViewportSize({ width, height: 844 })
            // The stored choice must win over the system colour scheme.
            await page.emulateMedia({ colorScheme: theme === 'dark' ? 'light' : 'dark' })
            await page.addInitScript(
              ({ locale, theme }) => {
                localStorage.setItem('ironrag.v1.locale', locale)
                localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
              },
              { locale, theme },
            )
            await loadDocumentGrid(
              page,
              `/documents?status=${bucket}`,
              (path) =>
                openMockedApp(page, path, {
                  authenticated: true,
                  telemetryConsent: 'denied',
                  documents: {
                    ...(empty ? { items: [] } : {}),
                    document: {
                      id: 'notice-document',
                      fileName: 'notice.md',
                      body: 'notice fixture',
                      status: 'ready',
                      readiness: bucket === 'graphgap' ? 'graph_sparse' : 'graph_ready',
                      vectorGap: bucket === 'vectorgap',
                    },
                    revisions: [],
                  },
                }),
              indexing,
            )
            await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
            const panel = page.getByRole('tabpanel')
            const notice = panel.getByRole(empty ? 'status' : 'note')
            await expect(notice).toBeVisible()
            if (empty) {
              await expect(panel.getByRole('table')).toHaveCount(0)
              await expect(panel.getByRole('note')).toHaveCount(0)
              await expect(notice.locator('strong')).not.toBeEmpty()
            } else {
              await expect(panel.getByRole('table')).toBeVisible()
              const body = notice.locator('.documents-filter-notice__body')
              await expect(body).toBeVisible()
              expect((await body.boundingBox())!.width).toBeGreaterThan(180)
            }
            await expect(page.locator('tbody').getByRole('checkbox')).toHaveCount(empty ? 0 : 1)
            const noticeBounds = await notice.boundingBox()
            expect(noticeBounds!.height).toBeLessThan(500)
            for (const part of await notice.locator('strong, p, small, button').all()) {
              const box = await part.boundingBox()
              expect(box!.x).toBeGreaterThanOrEqual(0)
              expect(box!.x + box!.width).toBeLessThanOrEqual(width)
            }
            if (!empty && bucket !== 'graphready') {
              const select = notice.getByRole('button', {
                name: locale === 'ru' ? /для повторной обработки/ : /to reprocess/,
              })
              await select.focus()
              await page.keyboard.press('Enter')
              await expect(page.locator('.bulk-bar')).toBeVisible()
            } else {
              await expect(notice.getByRole('button')).toHaveCount(1)
            }
            expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
            await notice.screenshot({
              path: testInfo.outputPath(`${bucket}-${empty ? 'empty' : 'select'}.png`),
            })
            if (width === 390 && bucket === 'vectorgap' && locale === 'ru') {
              await page.setViewportSize({ width: 320, height: 844 })
              await page.evaluate(() => {
                document.documentElement.style.fontSize = '200%'
              })
              await notice.screenshot({ path: testInfo.outputPath('notice-320-200.png') })
              for (const control of await notice.getByRole('button').all()) {
                expect(await control.evaluate((el) => el.scrollWidth <= el.clientWidth + 1)).toBe(
                  true,
                )
              }
              expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320)
            }
            if (empty) {
              if (bucket === 'vectorgap')
                await page.screenshot({ path: testInfo.outputPath('notice-viewport.png') })
              const clear = notice.getByRole('button', {
                name: locale === 'ru' ? 'Снять фильтр по индексу' : 'Clear indexing filter',
              })
              await clear.focus()
              await page.keyboard.press('Enter')
              await expect(clear).toHaveCount(0)
              await expect(page).not.toHaveURL(/[?&]status=/)
              await expect(panel).toBeFocused()
            }
            await issues.assertClean()
          })
        }
      }
    }
  }
}

test('separates document and graph totals with accessible breakdowns', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  const fixture = opsLibraryDashboard()
  const dashboard = opsLibraryDashboard({
    documentMetrics: {
      ...fixture.documentMetrics,
      failed: 0,
      graphReady: 43,
      graphSparse: 0,
      processing: 8,
      queued: 17,
      ready: 43,
      readable: 43,
      total: 68,
    },
    attention: [],
    recentDocuments: [],
    recentWebRuns: [],
  })

  await openMockedApp(page, '/dashboard', { authenticated: true, dashboard })

  const ready = page.getByRole('button', { name: 'Answer-ready 43 of 68' })
  const graph = page.getByRole('button', { name: 'Graph-ready 43 of 43' })
  await expect(graph).toBeVisible()
  const track = ready.locator('.dashboard-distribution-track')
  const first = track.locator('[data-status="ready"]')
  expect((await first.boundingBox())!.width / (await track.boundingBox())!.width).toBeCloseTo(
    43 / 68,
    3,
  )
  await first.hover()
  await expect(page.getByRole('tooltip')).toContainText('Ready for answers: 43 (63.2%)')
  await track.locator('[data-status="queued"]').hover()
  await expect(page.getByRole('tooltip')).toContainText('17 (25%)')
  await page.keyboard.press('Escape')
  await expect(page.getByRole('tooltip')).toHaveCount(0)
  await ready.focus()
  await page.keyboard.press('Enter')
  const details = page.getByRole('dialog', { name: 'Answer-ready' })
  await expect(details.getByRole('link').first()).toBeFocused()
  await expect(details.getByRole('link').first()).toHaveAttribute('href', '/documents?status=ready')
  await page.keyboard.press('Escape')
  await expect(ready).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(graph).toBeFocused()
  await page.keyboard.press('Space')
  await expect(page.getByRole('dialog').getByRole('link')).toContainText('100%')
  await page.keyboard.press('Escape')
  await expect(graph).toBeFocused()
  await expect(page.getByRole('tooltip')).toHaveCount(0)
  await page
    .locator('.coverage-panel')
    .screenshot({ path: testInfo.outputPath('readiness-desktop.png') })
  await page.setViewportSize({ width: 390, height: 844 })
  await expect(ready).toBeVisible()
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await page
    .locator('.coverage-panel')
    .screenshot({ path: testInfo.outputPath('readiness-mobile.png') })
  await page.evaluate(() => {
    localStorage.setItem('ironrag.v1.locale', 'ru')
    localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
  })
  await page.emulateMedia({ colorScheme: 'dark' })
  await page.reload()
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  await expect(page.getByRole('button', { name: 'К ответам 43 из 68' })).toBeVisible()
  await expect(page.getByRole('button', { name: 'К графу 43 из 43' })).toBeVisible()
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await page
    .locator('.coverage-panel')
    .screenshot({ path: testInfo.outputPath('readiness-mobile-ru-dark.png') })
  await page.setViewportSize({ width: 1440, height: 900 })
  await page
    .locator('.coverage-panel')
    .screenshot({ path: testInfo.outputPath('readiness-desktop-ru-dark.png') })
  await page.setViewportSize({ width: 320, height: 844 })
  await page.addStyleTag({ content: 'html { font-size: 200% }' })
  await page.getByRole('button', { name: 'К ответам 43 из 68' }).click()
  const breakdown = page.getByRole('dialog', { name: 'К ответам' })
  await expect(breakdown.getByRole('link').first()).toBeFocused()
  await expect(breakdown.getByRole('link').first()).toBeInViewport({ ratio: 1 })
  await breakdown.screenshot({ path: testInfo.outputPath('readiness-large-text.png') })
  for (const element of [breakdown, page.locator('.coverage-panel'), page.locator('main')]) {
    expect(await element.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1)
  }
  await page.keyboard.press('Escape')
  await issues.assertClean()
})

test('distinguishes the covered share from the remainder in forced colors', async ({
  page,
}, testInfo) => {
  await openMockedApp(page, '/dashboard', { authenticated: true })
  const panel = page.locator('.coverage-panel')
  const tracks = panel.locator('.dashboard-distribution-track')
  await expect(tracks).toHaveCount(2)
  for (const [width, colorScheme] of [
    [320, 'dark'],
    [1440, 'light'],
  ] as const) {
    await page.setViewportSize({ width, height: 844 })
    await page.emulateMedia({ forcedColors: 'active', colorScheme })
    for (const track of await tracks.all()) {
      const [covered, ...rest] = await track.locator('> span').evaluateAll((segments) =>
        segments.map((segment) => {
          const style = getComputedStyle(segment)
          return { fill: style.backgroundColor, outline: style.outlineStyle }
        }),
      )
      expect(rest.length).toBeGreaterThan(0)
      for (const segment of rest) {
        expect(segment.fill).not.toBe(covered!.fill)
        expect(segment.outline).not.toBe('none')
      }
    }
    await panel.screenshot({ path: testInfo.outputPath(`readiness-forced-${width}.png`) })
  }
})

test('explains memory readiness in everyday language and keeps technical terms optional', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page)

  await openMockedApp(page, '/dashboard', { authenticated: true })

  const readinessPanel = page.locator('.coverage-panel')
  const statusPanel = page.locator('.memory-status-panel')

  // The sidebar entry carries the same wording now, so this has to name the
  // header specifically rather than match "Dashboard" anywhere on screen.
  await expect(page.locator('.page-header .eyebrow')).toHaveText('Dashboard')
  await expect(page.getByRole('heading', { name: 'Readiness' })).toBeVisible()
  await expect(readinessPanel.getByRole('button', { name: /^Answer-ready/ })).toBeVisible()
  await expect(readinessPanel.getByRole('button', { name: 'Graph-ready 1 of 2' })).toBeVisible()
  await expect(page.getByRole('heading', { name: 'Notices' })).toBeVisible()
  await expect(
    statusPanel.getByRole('link', { name: /Documents with incomplete graph coverage: 1/ }),
  ).toHaveAttribute('href', '/documents?status=graphgap')
  await expect(
    statusPanel.getByText('Some documents were not added', { exact: true }),
  ).toBeVisible()

  // Several notices can be raised at once from independent sources, and only
  // identical codes are de-duplicated. Two of them reading almost the same
  // sentence leaves the reader unable to tell which one they already handled.
  const noticeTitles = await statusPanel.locator('.attention-item strong').allInnerTexts()
  expect(noticeTitles.length).toBeGreaterThan(1)
  expect(new Set(noticeTitles).size).toBe(noticeTitles.length)

  const technicalSummary = readinessPanel.getByText('Technical details', { exact: true })
  const technicalStat = readinessPanel.getByText('Objects and concepts', { exact: true })
  await expect(technicalSummary).toBeVisible()
  await expect(technicalStat).toBeHidden()

  await technicalSummary.click()
  await expect(technicalStat).toBeVisible()
  await issues.assertClean()
})

test('boots an authenticated shell and navigates without browser or API errors', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page)

  await openMockedApp(page, '/dashboard', { authenticated: true })

  const primaryNavigation = page.getByRole('navigation', { name: 'Navigation' })
  // The sidebar entry has to read the same as the screen it opens: an operator
  // who sees "Dashboard" at the top of the screen must be able to find
  // that same wording in the navigation.
  await expect(primaryNavigation.getByRole('link', { name: 'Dashboard' })).toBeVisible()
  await expect(page.locator('.page-header .eyebrow')).toHaveText('Dashboard')
  await expect(primaryNavigation.getByRole('link', { name: 'Documents' })).toBeVisible()
  await expect(primaryNavigation.getByRole('link', { name: 'Graph' })).toBeVisible()
  await expect(primaryNavigation.getByRole('link', { name: 'Assistant' })).toBeVisible()
  await expect(page.getByRole('heading', { name: 'Default Library' })).toBeVisible()

  await primaryNavigation.getByRole('link', { name: 'Assistant' }).click()
  await expect(page).toHaveURL(/\/assistant(?:\?|$)/u)
  await expect(page.getByRole('heading', { name: 'Assistant', exact: true })).toBeVisible()
  await expect(
    page.getByRole('textbox', { name: 'Ask a question about this library…', exact: true }),
  ).toBeVisible()
  await issues.assertClean()
})

test.describe('graph coverage on touch screens', () => {
  test.use({ hasTouch: true, viewport: { width: 320, height: 844 } })

  test('traces a gap to a readable document even when its readiness flag is graph_ready', async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await openMockedApp(page, '/dashboard', {
      authenticated: true,
      telemetryConsent: 'denied',
      documents: {
        document: {
          id: 'graph-gap',
          fileName: 'workshop.md',
          body: 'Workshop notes',
          graphGap: true,
          readiness: 'graph_ready',
          failureCode: 'graph_refresh_failed',
        },
        revisions: [],
      },
    })
    const graph = page.getByRole('button', { name: 'Graph-ready 1 of 2' })
    await graph.tap()
    const breakdown = page.getByRole('dialog')
    await expect(breakdown).toBeVisible()
    await expect(page.getByRole('tooltip')).toHaveCount(0)
    await breakdown.getByRole('link', { name: /^Missing some or all relationships/ }).tap()
    await expect(page).toHaveURL(/\/documents\?status=graphgap/)
    await expect(page.getByText('Documents with incomplete graph coverage')).toBeVisible()
    await page.getByRole('button', { name: 'Ready: Graph update failed' }).tap()
    const inspector = page.getByRole('dialog')
    await expect(inspector.getByRole('heading', { name: 'workshop.md' })).toBeVisible()
    await expect(inspector.getByText('Ready', { exact: true })).toBeVisible()
    await expect(inspector.getByText(/Search and answers still use the text/)).toBeVisible()
    await expect(inspector).not.toContainText('cannot be queried')
    await expect(page.getByRole('tooltip')).toHaveCount(0)
    await expect(inspector.getByText(/Select “Reprocess” for this document/)).toBeVisible()
    await expect(inspector.getByRole('button', { name: 'Reprocess' })).toBeEnabled()
    await page.screenshot({ path: testInfo.outputPath('graph-gap-inspector.png') })
    await inspector.getByRole('button', { name: 'Close', exact: true }).tap()
    await page.goBack()
    await expect(graph).toBeVisible()
    await issues.assertClean()
  })
})

const routes = [
  {
    label: /^Ready for answers/,
    bucket: 'ready',
    key: 'filters',
    value: '{"status":["ready"]}',
  },
  {
    label: /^Not ready/,
    bucket: 'notready',
    key: 'filters',
    value:
      '{"status":["processing","queued","paused","pending_materialization","failed","canceled","empty"]}',
  },
  {
    label: /^Included in the graph/,
    bucket: 'graphready',
    key: 'indexing',
    value: 'graph_ready',
  },
  {
    label: /^Missing some or all relationships/,
    bucket: 'graphgap',
    key: 'indexing',
    value: 'graph_gap',
  },
  {
    label: /^Processing or queued/,
    bucket: 'inflight',
    key: 'filters',
    value: '{"status":["processing","queued"]}',
  },
] as const
for (const route of routes) {
  test(`dashboard document drilldown preserves ${route.bucket} through navigation and the API request`, async ({
    page,
  }) => {
    const issues = watchBrowserIssues(page)
    await openMockedApp(page, '/dashboard', {
      authenticated: true,
      documents: {
        document: {
          id: 'route-document',
          fileName: 'route.md',
          body: 'Route test',
          readiness: route.bucket === 'graphgap' ? 'graph_sparse' : 'graph_ready',
          status:
            route.bucket === 'notready' || route.bucket === 'inflight' ? 'processing' : 'ready',
        },
        revisions: [],
      },
    })
    const request = page.waitForRequest((request) => {
      const url = new URL(request.url())
      return (
        request.method() === 'GET' &&
        url.pathname.endsWith('/documents') &&
        url.searchParams.get(route.key) === route.value
      )
    })
    if (route.bucket !== 'notready') {
      const name = route.key === 'indexing' ? /^Graph-ready/ : /^Answer-ready/
      await page.getByRole('button', { name }).click()
    }
    await page.getByRole('link', { name: route.label }).click()
    await request
    await expect(page).toHaveURL(new RegExp(`/documents\\?status=${route.bucket}(?:&|$)`))
    await expect(page.getByRole('heading', { name: 'Documents', exact: true })).toBeVisible()
    await issues.assertClean()
  })
}

test('dashboard semantic-index drilldown preserves its scope and selection on desktop and mobile', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  const vectorFixture = opsLibraryDashboard({
    attention: [
      {
        code: 'vector_index_gap',
        title: 'gap',
        detail: 'gap',
        level: 'error',
        routePath: '/documents?status=vectorgap',
      },
    ],
  })
  await openMockedApp(page, '/dashboard', {
    authenticated: true,
    dashboard: vectorFixture,
    documents: {
      document: {
        id: 'vector-gap-document',
        fileName: 'missing-semantic-index.md',
        body: 'Semantic index test',
        vectorGap: true,
      },
      revisions: [],
    },
  })
  const vectorRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return url.pathname.endsWith('/documents') && url.searchParams.get('indexing') === 'vector_gap'
  })
  await page.locator('.attention-item').click()
  await vectorRequest
  await expect(page).toHaveURL(/\/documents\?status=vectorgap(?:&|$)/u)
  await expect(page.getByRole('heading', { name: 'Documents', exact: true })).toBeVisible()
  await expect(page.getByRole('note')).toContainText('Documents missing their semantic index')
  const row = page.getByRole('row').filter({ hasText: 'missing-semantic-index.md' })
  const reprocess = row.getByRole('button', {
    name: 'Reprocess · missing-semantic-index.md',
    exact: true,
  })
  await expect(reprocess).toBeEnabled()
  await page.getByRole('button', { name: 'Select 1 to reprocess' }).click()
  await expect(page.locator('.bulk-bar')).toBeVisible()
  await page
    .locator('.documents-filter-notice')
    .screenshot({ path: testInfo.outputPath('semantic-gap-desktop.png') })
  await page.setViewportSize({ width: 390, height: 844 })
  await expect(page.getByRole('note')).toBeVisible()
  await expect(reprocess).toBeEnabled()
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await page
    .locator('.documents-filter-notice')
    .screenshot({ path: testInfo.outputPath('semantic-gap-mobile.png') })
  await issues.assertClean()
})
