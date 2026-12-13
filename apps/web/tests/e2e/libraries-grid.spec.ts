import { expect, test, type Page, type TestInfo } from '@playwright/test'
import type { BrowserMockConfig } from '../../src/shared/api/mocks/e2e'
import type {
  CatalogLibraryResponse,
  IngestQueueItemResponse,
} from '../../src/shared/api/generated'
import { chooseOption, contrast, openMockedApp, watchBrowserIssues } from './mock-app'

const libraries = ['Alpha library', 'Beta library', 'Null cost library'].map(
  (displayName, index): CatalogLibraryResponse => ({
    id: `grid-library-${index}`,
    workspaceId: `grid-workspace-${index}`,
    displayName,
    slug: `grid-library-${index}`,
    description: null,
    extractionPrompt: null,
    lifecycleState: index === 0 ? 'active' : 'archived',
    includeDocumentHintInMcpAnswers: false,
    ingestionReadiness: { ready: index === 0, missingBindingPurposes: [] },
    runtimeReadiness: { missingBindingPurposes: [] },
    recognitionPolicy: { rasterImageEngine: 'vision' },
    retrievalConfig: { lexical: { textSearchConfig: 'english' } },
    webIngestPolicy: {
      crawlFilter: { allowPatterns: [], blockPatterns: [] },
      materializationFilter: { allowPatterns: [], blockPatterns: [] },
    },
  }),
)

const items: IngestQueueItemResponse[] = []

const libraryGrid: NonNullable<BrowserMockConfig['libraryQueue']> = {
  catalog: libraries,
  items,
  libraries: {
    items: libraries.map((library, index) => ({
      ...library,
      documentCount: [1234, 0, 17][index]!,
      queuedJobCount: index + 3,
      workspace: {
        id: library.workspaceId,
        slug: `grid-workspace-${index}`,
        displayName: `Grid workspace ${index}`,
      },
      costSummary:
        index === 2
          ? null
          : {
              totalCost: '1.2345',
              currencyCode: index === 0 ? 'USD' : 'EUR',
              documentCount: 1000,
              providerCallCount: 4,
              unpricedProviderCallCount: index === 0 ? 0 : 3,
              costCoverage: index === 0 ? 'complete' : 'partial',
            },
      costValue:
        index === 2
          ? null
          : {
              amount: '1.23',
              currencyCode: index === 0 ? 'USD' : 'EUR',
              coverage: index === 0 ? 'complete' : 'partial',
              unpricedCallCount: index === 0 ? 0 : 3,
            },
    })),
    totalCount: 3,
    facets: { activeCount: 1, readyCount: 1, workspaceCount: 3 },
    aggregateCostSummary: null,
  },
}

for (const width of [1440, 320]) {
  for (const theme of ['light', 'dark']) {
    test(`retains the library draft across nested dialogs in ${theme} at ${width}px`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      await page.setViewportSize({ width, height: width === 320 ? 640 : 900 })
      await page.addInitScript(
        (theme) => localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme)),
        theme,
      )
      await openMockedApp(page, '/admin/libraries', {
        authenticated: true,
        telemetryConsent: 'denied',
        libraryQueue: libraryGrid,
      })
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      const row = page.getByRole('row').filter({ hasText: 'Alpha library' })
      const open = row.getByRole('button', { name: /Alpha library/ })
      await open.press('Enter')
      const inspector = page.getByRole('dialog', { name: 'Alpha library' })
      const name = inspector.getByRole('textbox', { name: 'Display name' })
      await name.fill('Local draft')
      const lifecycle = inspector.getByRole('combobox', { name: 'Lifecycle' })
      await chooseOption(lifecycle, 'Archived')
      await expect(lifecycle).toBeFocused()
      await expect(lifecycle).toHaveText('Archived')
      expect(
        await inspector
          .locator('.dialog-body')
          .evaluate((node) => node.scrollWidth - node.clientWidth),
      ).toBe(0)
      await page.screenshot({ path: testInfo.outputPath('library-settings.png') })
      const remove = inspector.getByRole('button', { name: 'Delete' })
      await remove.press('Enter')
      const confirmation = page.getByRole('dialog', { name: 'Delete library?' })
      await expect(confirmation).toHaveAccessibleDescription(/Alpha library/)
      await expect(confirmation.getByRole('button', { name: 'Cancel' })).toBeFocused()
      await page.keyboard.press('Escape')
      await expect(remove).toBeFocused()
      const restore = inspector.getByRole('button', { name: 'Restore' })
      await restore.press('Enter')
      const dialog = page.getByRole('dialog', { name: 'Restore', exact: true })
      const upload = dialog.getByLabel('Choose snapshot archive')
      await dialog.getByRole('button', { name: 'Close', exact: true }).press('Tab')
      await expect(upload).toBeFocused()
      const chooser = page.waitForEvent('filechooser')
      await upload.press('Enter')
      const fileChooser = await chooser
      await fileChooser.setFiles({
        name: `${'a'.repeat(65)}.tar.zst`,
        mimeType: 'application/zstd',
        buffer: Buffer.from('fixture'),
      })
      await expect(dialog.getByRole('button', { name: 'Restore' })).toBeEnabled()
      const target = dialog.getByRole('combobox', { name: 'Restore target' })
      const mode = dialog.getByRole('combobox', { name: 'If data already exists' })
      await chooseOption(mode, 'Replace existing data')
      await expect(mode).toHaveAccessibleDescription(/Alpha library/)
      await chooseOption(target, 'Workspace: Grid workspace 0')
      await expect(mode).toHaveText('Stop the restore')
      await expect(dialog.getByRole('alert')).toHaveCount(0)
      await chooseOption(mode, 'Replace existing data')
      const warning = dialog.getByRole('alert')
      await expect(warning).toContainText('Grid workspace 0')
      const colors = await warning.evaluate((node) => {
        const { color, backgroundColor } = getComputedStyle(node)
        return { color, backgroundColor }
      })
      expect(contrast(colors.color, colors.backgroundColor)).toBeGreaterThanOrEqual(4.5)
      await page.screenshot({ path: testInfo.outputPath('restore.png') })
      if (width === 320) await page.addStyleTag({ content: 'html {font-size:200%}' })
      await mode.press('Enter')
      await expect(page.getByRole('listbox')).toBeVisible()
      await page.keyboard.press('Escape')
      await expect(mode).toBeFocused()
      expect(
        await dialog
          .locator('.dialog-body')
          .evaluate((node) => node.scrollWidth - node.clientWidth),
      ).toBe(0)
      await page.keyboard.press('Escape')
      await expect(restore).toBeFocused()
      await expect(name).toHaveValue('Local draft')
      await expect(lifecycle).toHaveText('Archived')
      await page.keyboard.press('Escape')
      const discard = page.getByRole('dialog', { name: 'Unsaved changes' })
      await expect(discard).toHaveAccessibleDescription(/Alpha library/)
      await expect(discard.getByRole('button', { name: 'Cancel' })).toBeFocused()
      await page.keyboard.press('Escape')
      await expect(restore).toBeFocused()
      await expect(name).toHaveValue('Local draft')
      await inspector.getByRole('button', { name: 'Cancel' }).press('Enter')
      await expect(discard.getByRole('button', { name: 'Cancel' })).toBeFocused()
      await page.screenshot({ path: testInfo.outputPath('discard-library.png') })
      await discard.getByRole('button', { name: 'Close without saving' }).press('Enter')
      await expect(open).toBeFocused()
      await open.press('Enter')
      await expect(name).toHaveValue('Alpha library')
      await expect(discard).toHaveCount(0)
      await page.keyboard.press('Escape')
      await expect(open).toBeFocused()
      await issues.assertClean()
    })
  }
}

test('keeps library actions and both backup targets reachable with enlarged text', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await page.setViewportSize({ width: 320, height: 600 })
  await page.addInitScript(() => {
    localStorage.setItem('ironrag.v1.locale', 'ru')
    localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
  })
  await openMockedApp(page, '/admin/libraries', {
    authenticated: true,
    telemetryConsent: 'denied',
    libraryQueue: libraryGrid,
  })
  await page.addStyleTag({ content: 'html { font-size: 200% }' })
  const row = page.getByRole('row').filter({ hasText: 'Alpha library' })
  const open = row.getByRole('button', { name: /Alpha library/ })
  await open.press('Enter')
  const inspector = page.getByRole('dialog', { name: 'Alpha library' })
  const save = inspector.getByRole('button', { name: 'Сохранить' })
  const name = inspector.getByRole('textbox', { name: 'Название', exact: true })
  await expect(name).toHaveValue('Alpha library')
  await expect(save).toBeDisabled()
  await name.fill('Изменение')
  await expect(save).toBeEnabled()
  await save.focus()
  await expect(save).toBeInViewport({ ratio: 1 })
  await name.fill('Alpha library')
  await expect(save).toBeDisabled()
  await expect(inspector.getByRole('link', { name: 'Настроить привязки' })).toHaveAttribute(
    'href',
    '/admin/ai?scope=library&lib=grid-library-0',
  )
  await expect(inspector.getByRole('button', { name: 'Скачать рабочее пространство' })).toHaveCount(
    0,
  )
  await page.keyboard.press('Escape')
  await expect(open).toBeFocused()

  const backup = row.getByRole('button', { name: 'Создать резервную копию' })
  await backup.press('Enter')
  const dialog = page.getByRole('dialog', { name: 'Создать резервную копию' })
  const source = dialog.getByRole('checkbox', { name: 'Исходные файлы' })
  await source.focus()
  await expect(source).toBeInViewport({ ratio: 1 })
  await source.press('Space')
  await expect(source).not.toBeChecked()
  for (const name of ['Скачать рабочее пространство', 'Скачать библиотеку']) {
    const target = dialog.getByRole('button', { name })
    await target.focus()
    await expect(target).toBeInViewport({ ratio: 1 })
    expect(await dialog.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0)
  }
  await page.screenshot({ path: testInfo.outputPath('backup-actions.png') })
  await page.keyboard.press('Escape')
  await expect(backup).toBeFocused()
  await issues.assertClean()
})

for (const { width, theme } of [
  { width: 1440, theme: 'dark' },
  { width: 320, theme: 'light' },
]) {
  test(`clears library sort and restores it from history at ${width}px in ${theme}`, async ({
    page,
  }) => {
    const issues = watchBrowserIssues(page)
    await page.setViewportSize({ width, height: 844 })
    await page.addInitScript((theme) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
    }, theme)
    await openMockedApp(page, '/admin/libraries', {
      authenticated: true,
      libraryQueue: libraryGrid,
    })
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    const table = page.getByRole('table')
    const library = table.getByRole('columnheader', { name: /Library:/ })
    await library.getByRole('button', { name: 'Library: Sort ascending' }).press('Enter')
    await expect(library).toHaveAttribute('aria-sort', 'ascending')
    const sorted = listRequest(page)
    await library.getByRole('button', { name: 'Library: Sort descending' }).press('Enter')
    expect(new URL((await sorted).url()).searchParams.get('sortOrder')).toBe('desc')
    await library.getByRole('button', { name: 'Library: Clear sort' }).press('Enter')
    await expect(table.locator('[aria-sort]')).toHaveCount(0)
    await expect(page).not.toHaveURL(/[?&]sort=/)
    await expect(library.getByRole('button', { name: 'Library: Sort ascending' })).toBeFocused()
    await page.goBack()
    await expect(library).toHaveAttribute('aria-sort', 'descending')
    await page.goForward()
    await expect(table.locator('[aria-sort]')).toHaveCount(0)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await issues.assertClean()
  })
}

for (const { width, theme } of [
  { width: 1440, theme: 'light' },
  { width: 390, theme: 'dark' },
]) {
  test(`uses current document counts in rows and filters at ${width}px in ${theme}`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page)
    await page.setViewportSize({ width, height: 844 })
    await page.addInitScript((theme) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
    }, theme)
    await openMockedApp(page, '/admin/libraries', {
      authenticated: true,
      libraryQueue: libraryGrid,
    })
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    const table = page.getByRole('table')
    for (const [index, count] of ['1,234', '0', '17'].entries()) {
      const row = table.getByRole('row').filter({ hasText: libraries[index]!.displayName })
      await expect(row.getByRole('cell', { name: count, exact: true })).toBeVisible()
    }
    const sort = table.getByRole('button', { name: 'Documents: Sort ascending' })
    const sorted = listRequest(page)
    await sort.press('Enter')
    expect(new URL((await sorted).url()).searchParams.get('sortBy')).toBe('documents')
    await table.getByRole('button', { name: 'Values in Documents' }).click()
    const dialog = page.getByRole('dialog', { name: 'Documents', exact: true })
    await expect(dialog.getByRole('checkbox')).toHaveCount(3)
    await dialog.getByRole('searchbox', { name: 'Search values' }).fill('1,234')
    await expect(dialog.getByRole('checkbox')).toHaveCount(1)
    const filtered = listRequest(page)
    await dialog.getByRole('checkbox', { name: /^1,234/ }).click()
    expect(JSON.parse(new URL((await filtered).url()).searchParams.get('filters')!)).toEqual({
      documents: [1234],
    })
    await page.keyboard.press('Escape')
    await expect(dialog).toBeHidden()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath('current-documents.png') })
    await issues.assertClean()
  })

  test(`creates and selects an exact library at ${width}px in ${theme}`, async ({
    page,
  }, testInfo) => {
    const workspaces = libraryGrid.libraries.items.map(({ workspace }) => ({
      id: workspace.id,
      name: workspace.displayName,
      slug: workspace.slug,
    }))
    const target = workspaces[1]!
    const name = 'ResearchLibraryForQuarterlyReviewWithOneLongUnbrokenName'
    const created = {
      ...libraries[0]!,
      id: 'grid-library-new',
      slug: 'research-library-new',
      workspaceId: target.id,
      displayName: name,
    }
    const writes: Array<{ path: string; body: unknown }> = []
    await page.setViewportSize({ width, height: 844 })
    await page.addInitScript((theme) => {
      localStorage.setItem('ironrag.v1.locale', 'en')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
    }, theme)
    page.on('request', (request) => {
      const path = new URL(request.url()).pathname
      if (
        request.method() === 'POST' &&
        /^\/v1\/catalog\/workspaces\/[^/]+\/libraries$/.test(path)
      ) {
        writes.push({ path, body: request.postDataJSON() })
      }
    })
    const issues = watchBrowserIssues(page)
    await openMockedApp(page, '/admin/libraries', {
      authenticated: true,
      telemetryConsent: 'denied',
      libraries,
      libraryQueue: libraryGrid,
      workspaces,
      libraryCreation: created,
    })
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    const action = page.getByRole('button', { name: 'Create library', exact: true })
    await action.focus()
    await page.keyboard.press('Enter')
    const dialog = page.getByRole('dialog', { name: 'Create library' })
    const scope = dialog.getByRole('combobox', { name: 'Workspace' })
    await expect(scope).toHaveText(workspaces[0]!.name)
    await chooseOption(scope, target.name)
    const input = dialog.getByRole('textbox', { name: 'Library name' })
    await input.fill(` ${name} `)
    await expect(dialog.getByRole('button', { name: 'Create library' })).toBeInViewport()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath(`new-library-${theme}-${width}.png`) })
    // The target is deliberately omitted from the bounded session sample.
    const reread = page.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === `/v1/catalog/libraries/${created.id}` &&
        response.request().method() === 'GET' &&
        response.ok(),
    )
    await input.press('Enter')
    await expect(dialog).toBeHidden()
    // Closing the dialog returns focus to the control that opened it.
    await expect(action).toBeFocused()
    await reread
    await expect(page.locator('.context-switcher')).toContainText(name)
    expect(writes).toEqual([
      { path: `/v1/catalog/workspaces/${target.id}/libraries`, body: { displayName: name } },
    ])
    await issues.assertClean()
  })

  test(`shows only the workspace refresh error at ${width}px in ${theme}`, async ({
    page,
  }, testInfo) => {
    const now = new Date()
    const workspace = libraryGrid.libraries.items[0]!.workspace
    const writes: string[] = []
    const pageErrors: string[] = []
    await page.setViewportSize({ width, height: 844 })
    await page.clock.setFixedTime(now)
    await page.addInitScript((theme) => {
      localStorage.setItem('ironrag.v1.locale', 'en')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
    }, theme)
    page.on('request', (request) => {
      const path = new URL(request.url()).pathname
      if (path.startsWith('/v1/') && !['GET', 'HEAD'].includes(request.method())) {
        writes.push(`${request.method()} ${path}`)
      }
    })
    page.on('pageerror', (error) => pageErrors.push(error.message))
    await openMockedApp(page, '/admin/libraries', {
      authenticated: true,
      telemetryConsent: 'denied',
      libraries,
      libraryQueue: libraryGrid,
      workspaces: [{ id: workspace.id, name: workspace.displayName, slug: workspace.slug }],
      catalogWorkspaces: [],
      catalogWorkspaceRefetchError: true,
    })
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    const action = page.getByRole('button', { name: 'Create library', exact: true })
    const dialog = page.getByRole('dialog', { name: 'Create library' })
    const emptyHint = 'No workspace is available for a new library.'
    await action.focus()
    await page.keyboard.press('Enter')
    await expect(dialog.getByRole('combobox', { name: 'Workspace' })).toHaveAccessibleDescription(
      emptyHint,
    )
    await page.keyboard.press('Escape')
    await expect(dialog).toBeHidden()
    await expect(action).toBeFocused()

    await page.clock.setFixedTime(new Date(now.getTime() + 31_000))
    await page.keyboard.press('Enter')
    await expect(dialog.getByText('Could not load workspaces.')).toBeVisible()
    await expect(dialog.getByText(emptyHint)).toHaveCount(0)
    await expect(dialog.getByRole('button', { name: 'Try again' })).toBeEnabled()
    await expect(dialog.getByRole('button', { name: 'Create library' })).toBeDisabled()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath('workspace-refresh-error.png') })
    expect(pageErrors).toEqual([])
    expect(writes).toEqual([])
  })
}

test('selects a created library after refreshing a stale workspace list', async ({
  page,
}, testInfo) => {
  const workspaces = libraryGrid.libraries.items.map(({ workspace }) => ({
    id: workspace.id,
    name: workspace.displayName,
    slug: workspace.slug,
  }))
  const target = workspaces[1]!
  const name = 'LibraryOutsideTheShell'
  const created = {
    ...libraries[0]!,
    id: 'grid-library-unshown',
    slug: 'library-outside-the-shell',
    workspaceId: target.id,
    displayName: name,
  }
  const writes: Array<{ path: string; body: unknown }> = []
  const pinnedReads: Array<{ workspaceId: string | null; libraryId: string | null }> = []
  await page.setViewportSize({ width: 1440, height: 844 })
  await page.addInitScript(() => {
    localStorage.setItem('ironrag.v1.locale', 'en')
    localStorage.setItem('ironrag.v1.theme', JSON.stringify('light'))
  })
  page.on('request', (request) => {
    const { pathname: path, searchParams } = new URL(request.url())
    if (request.method() === 'POST' && /^\/v1\/catalog\/workspaces\/[^/]+\/libraries$/.test(path)) {
      writes.push({ path, body: request.postDataJSON() })
    }
    if (
      path === '/v1/iam/context' &&
      request.method() === 'GET' &&
      searchParams.has('activeLibraryId')
    ) {
      pinnedReads.push({
        workspaceId: searchParams.get('activeWorkspaceId'),
        libraryId: searchParams.get('activeLibraryId'),
      })
    }
  })
  const issues = watchBrowserIssues(page)
  await openMockedApp(page, '/admin/libraries', {
    authenticated: true,
    telemetryConsent: 'denied',
    libraries,
    libraryQueue: libraryGrid,
    // The workspace was added after the initial bootstrap sample.
    workspaces: [workspaces[0]!],
    catalogWorkspaces: workspaces,
    libraryCreation: created,
  })
  await page.getByRole('button', { name: 'Create library', exact: true }).click()
  const dialog = page.getByRole('dialog', { name: 'Create library' })
  await chooseOption(dialog.getByRole('combobox', { name: 'Workspace' }), target.name)
  await dialog.getByRole('textbox', { name: 'Library name' }).fill(name)
  await dialog.getByRole('button', { name: 'Create library' }).click()

  await expect(dialog).toBeHidden()
  await expect(page.locator('.context-switcher')).toContainText(name)
  expect(pinnedReads).toEqual([{ workspaceId: target.id, libraryId: created.id }])
  expect(writes).toEqual([
    { path: `/v1/catalog/workspaces/${target.id}/libraries`, body: { displayName: name } },
  ])
  await page.screenshot({ path: testInfo.outputPath('created-library-selected.png') })
  await issues.assertClean()
})

async function verifyCostFacet(page: Page, testInfo: TestInfo) {
  const label = '≥ EUR 1.23 · 3 unpriced calls'
  await page.getByRole('button', { name: 'Values in Cost' }).click()
  const filter = page.getByRole('dialog', { name: 'Cost', exact: true })
  const search = filter.getByRole('searchbox', { name: 'Search values', exact: true })
  const facetRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      url.pathname === '/v1/admin/libraries/facets' && url.searchParams.get('facetSearch') === label
    )
  })
  await search.fill(label)
  const facetQuery = new URL((await facetRequest).url()).searchParams
  expect(JSON.parse(facetQuery.get('facetSearchHints')!)).toEqual({
    costs: [{ amount: '1.23', currencyCode: 'EUR', coverage: 'partial', unpricedCallCount: 3 }],
  })
  await expect(filter.getByText(label, { exact: true })).toBeVisible()
  await expect(filter.getByRole('checkbox')).toHaveCount(1)
  await page.screenshot({ path: testInfo.outputPath('libraries-cost-facet.png'), fullPage: false })

  await search.fill('')
  const nullOption = filter.getByText('∅', { exact: true })
  await expect(nullOption).toBeVisible()
  // Copy the shared menu's rendered label, not the feature's cost-unknown label.
  const nullLabel = await nullOption.innerText()
  const nullRequest = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      url.pathname === '/v1/admin/libraries/facets' &&
      url.searchParams.get('facetSearch') === nullLabel
    )
  })
  await search.fill(nullLabel)
  const nullQuery = new URL((await nullRequest).url()).searchParams
  expect(JSON.parse(nullQuery.get('facetSearchHints')!)).toEqual({ unavailable: true })
  await expect(nullOption).toBeVisible()
  await expect(filter.getByRole('checkbox')).toHaveCount(1)
  await page.screenshot({
    path: testInfo.outputPath('libraries-null-cost-facet.png'),
    fullPage: false,
  })
  await page.keyboard.press('Escape')
}

function listRequest(page: Page) {
  return page.waitForRequest(
    (request) =>
      new URL(request.url()).pathname === '/v1/admin/libraries' && request.method() === 'GET',
  )
}

test('one whole-table search reaches the server over a numeric displayed value', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  await openMockedApp(page, '/admin/libraries', { authenticated: true, libraryQueue: libraryGrid })
  await expect(page.getByRole('heading', { name: 'Libraries', exact: true })).toBeVisible()

  await verifyCostFacet(page, testInfo)

  const request = listRequest(page)
  await page.getByRole('searchbox', { name: 'Library or workspace' }).fill('3')
  const query = new URL((await request).url()).searchParams
  expect(query.get('search')).toBe('3')
  // The term names the queue column's displayed value, so the client also sends
  // the typed number hint; the server ORs it with the text search.
  expect(query.get('searchHints')).toContain('"numbers":[3]')
  await issues.assertClean()
})

test('header sort and column filter reach the server, then the queue link opens its scope', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  await page.setViewportSize({ width: 390, height: 844 })
  await openMockedApp(page, '/admin/libraries', { authenticated: true, libraryQueue: libraryGrid })
  await verifyCostFacet(page, testInfo)

  const table = page.locator('table')
  await table.getByRole('button', { name: 'In queue: Sort ascending' }).click()
  const sorted = page.waitForRequest((request) => {
    const url = new URL(request.url())
    return (
      url.pathname === '/v1/admin/libraries' &&
      url.searchParams.get('sortBy') === 'queue' &&
      url.searchParams.get('sortOrder') === 'desc'
    )
  })
  await table.getByRole('button', { name: 'In queue: Sort descending' }).click()
  const sortQuery = new URL((await sorted).url()).searchParams
  expect(sortQuery.get('sortBy')).toBe('queue')
  expect(sortQuery.get('sortOrder')).toBe('desc')

  await table.getByRole('button', { name: /^Values in Workspace/ }).click()
  const workspaceFilter = page.getByRole('dialog', { name: 'Workspace', exact: true })
  const filtered = listRequest(page)
  const workspace = workspaceFilter.getByRole('checkbox', { name: /^Grid workspace 0/ })
  await workspace.click()
  await expect(workspace).toBeChecked()
  const filterQuery = new URL((await filtered).url()).searchParams
  expect(filterQuery.get('filters')).toContain('Grid workspace 0')
  const sharedUrl = new URL(page.url())
  expect(sharedUrl.searchParams.get('sort')).toBe('queue:desc')
  expect(sharedUrl.searchParams.get('filters')).toContain('Grid workspace 0')

  await page.keyboard.press('Escape')
  await page.goBack()
  await expect.poll(() => new URL(page.url()).searchParams.get('filters')).toBeNull()
  await page.goForward()
  await expect
    .poll(() => new URL(page.url()).searchParams.get('filters'))
    .toContain('Grid workspace 0')
  const link = table.getByRole('link', {
    name: 'Open queue for Alpha library — jobs: 3',
    exact: true,
  })
  await expect(link).toHaveAttribute('href', /libraryId=grid-library-0&status=queued/u)
  await issues.assertClean()
})
