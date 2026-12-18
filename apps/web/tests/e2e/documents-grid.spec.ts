import { expect, test, type Locator, type Page } from '@playwright/test'
import type { DocumentsMockConfig } from '../../src/shared/api/mocks/e2e'
import documentGridItems from '../../src/shared/api/mocks/fixtures/document-grid'
import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { shellViewerFixture } from '../../src/shared/api/mocks/fixtures/iam-session-resolve'
import {
  contrast,
  expectSelectToFit,
  loadDocumentGrid,
  openMockedApp,
  watchBrowserIssues,
} from './mock-app'

const items = documentGridItems()
const documents = {
  items,
  document: { id: items[0]!.id, fileName: items[0]!.fileName, body: 'grid fixture' },
  revisions: [],
}

for (const role of ['admin', 'operator', 'viewer'] as const) {
  for (const theme of ['light', 'dark'] as const) {
    for (const width of [1440, 320]) {
      test(`document view history for ${role}, ${theme}, ${width}px`, async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        await page.setViewportSize({ width, height: 844 })
        await page.addInitScript((value) => {
          localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
        }, theme)
        await loadDocumentGrid(page, '/documents', (path) =>
          openMockedApp(page, path, {
            authenticated: true,
            telemetryConsent: 'denied',
            viewer: { ...shellViewerFixture, role, isAdmin: role === 'admin', accessLabel: role },
            documents,
          }),
        )
        const webTab = page.getByRole('tab', { name: /Web Ingest/ })
        await webTab.focus()
        await expect(webTab).toBeFocused()
        await page.keyboard.press('Enter')
        await expect(webTab).toHaveAttribute('aria-selected', 'true')
        await expect(page).toHaveURL(/[?&]tab=web(?:&|$)/)
        await page.screenshot({ path: testInfo.outputPath(`web-${role}-${theme}-${width}.png`) })
        await page.goBack()
        await expect(page.getByRole('tab', { name: 'List' })).toHaveAttribute(
          'aria-selected',
          'true',
        )
        const documentLink = page.getByRole('button', { name: /^Row document 00/ })
        if (role === 'admin') {
          for (const index of [0, 2]) {
            await expect(
              page.getByRole('button', {
                name: `Reprocess · ${items[index]!.fileName}`,
                exact: true,
              }),
            ).toBeVisible()
          }
        }
        await documentLink.click()
        const inspector = page.getByRole('dialog', { name: 'Document inspector' })
        await expect(inspector.getByRole('button', { name: 'Close', exact: true })).toBeFocused()
        await page.keyboard.press('Escape')
        await expect(inspector).toBeHidden()
        await expect(documentLink).toBeFocused()
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await issues.assertClean()
      })
    }
  }
}

for (const theme of ['light', 'dark'] as const) {
  test(`inspector keeps focus across layout changes and returns it to the second row in ${theme}`, async ({
    page,
  }) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width: 1440, height: 844 })
    await page.addInitScript((value) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
    }, theme)
    await loadDocumentGrid(page, '/documents', (path) =>
      openMockedApp(page, path, {
        authenticated: true,
        telemetryConsent: 'denied',
        documents,
      }),
    )
    const first = page.getByRole('button', { name: /^Row document 00/ })
    await first.click()
    const inspector = page.getByRole('dialog', { name: 'Document inspector' })
    const close = inspector.getByRole('button', { name: 'Close', exact: true })
    await expect(close).toBeFocused()

    const second = page.getByRole('button', { name: /^Row document 01/ })
    await second.click()
    await expect(inspector.getByRole('heading', { name: items[1]!.fileName! })).toBeVisible()
    await expect(close).toBeFocused()
    await page.setViewportSize({ width: 1279, height: 844 })
    await expect(second).toBeHidden()
    await expect(close).toBeFocused()
    await page.setViewportSize({ width: 1280, height: 844 })
    await expect(second).toBeVisible()
    await expect(close).toBeFocused()
    await page.keyboard.press('Escape')
    await expect(inspector).toBeHidden()
    await expect(second).toBeFocused()
    await issues.assertClean()
  })

  test(`narrow inspector keeps focus inside and closes from Escape or the backdrop in ${theme}`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width: 320, height: 844 })
    await page.addInitScript((value) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
    }, theme)
    await loadDocumentGrid(page, '/documents', (path) =>
      openMockedApp(page, path, {
        authenticated: true,
        telemetryConsent: 'denied',
        documents,
      }),
    )
    const opener = page.getByRole('button', { name: /^Row document 00/ })
    await opener.click()
    const inspector = page.getByRole('dialog', { name: 'Document inspector' })
    const close = inspector.getByRole('button', { name: 'Close', exact: true })
    await expect(close).toBeFocused()
    await expect(opener).toBeHidden()
    await expect(inspector).toBeInViewport({ ratio: 1 })
    await page.screenshot({ path: testInfo.outputPath(`inspector-${theme}-320.png`) })
    await page.keyboard.press('Shift+Tab')
    await expect(inspector.locator(':focus')).toHaveCount(1)
    await expect(close).not.toBeFocused()
    await page.keyboard.press('Tab')
    await expect(close).toBeFocused()
    await page.keyboard.press('Shift+Tab')
    await page.keyboard.press('Escape')
    await expect(inspector).toBeHidden()
    await expect(opener).toBeFocused()

    await page.setViewportSize({ width: 768, height: 844 })
    await opener.click()
    await expect(inspector).toBeVisible()
    await page.mouse.click(8, 500)
    await expect(inspector).toBeHidden()
    await expect(opener).toBeFocused()
    await issues.assertClean()
  })
}

test('resizing keeps the file picker above the inspector until Escape', async ({ page }) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await page.setViewportSize({ width: 1440, height: 844 })
  await loadDocumentGrid(page, '/documents', (path) =>
    openMockedApp(page, path, { authenticated: true, telemetryConsent: 'denied', documents }),
  )
  const opener = page.getByRole('button', { name: /^Row document 00/ })
  const inspector = page.getByRole('dialog', { name: 'Document inspector' })
  const picker = page.getByRole('dialog', { name: 'Replace File', exact: true })
  for (const width of [375, 1440]) {
    await opener.press('Enter')
    await inspector.getByRole('button', { name: 'Replace File' }).click()
    await expect(picker.locator(':focus')).toHaveCount(1)
    await page.setViewportSize({ width, height: 844 })
    await page.keyboard.press('Tab')
    await expect(picker.locator(':focus')).toHaveCount(1)
    await page.keyboard.press('Escape')
    await expect(picker).toBeHidden()
    await expect(inspector.getByRole('button', { name: 'Close', exact: true })).toBeFocused()
    await page.keyboard.press('Escape')
    await expect(inspector).toBeHidden()
    await expect(opener).toBeFocused()
  }
  await issues.assertClean()
})

for (const width of [1440, 390]) {
  test(`delete asks once and starts on Cancel at ${width}px`, async ({ page }) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: 844 })
    await loadDocumentGrid(page, '/documents', (path) =>
      openMockedApp(page, path, { authenticated: true, telemetryConsent: 'denied', documents }),
    )
    await page.getByRole('button', { name: /^Row document 00/ }).click()
    const inspector = page.getByRole('dialog', { name: 'Document inspector' })
    await inspector.getByLabel('More actions', { exact: true }).click()
    const remove = inspector.getByRole('button', { name: 'Delete', exact: true })
    await remove.press('Enter')
    const confirm = page.getByRole('dialog', { name: 'Delete Document' })
    await expect(confirm.getByRole('button', { name: 'Cancel' })).toBeFocused()
    await expect(confirm.getByText('This will permanently remove', { exact: false })).toHaveCount(1)
    await page.keyboard.press('Escape')
    await expect(confirm).toBeHidden()
    await expect(remove).toBeFocused()
    await issues.assertClean()
  })

  test(`shows why a bulk retry failed without hiding the documents at ${width}px`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page)
    const operationId = '019f8aad-86a5-7183-bb73-000000000103'
    const workspaceId = 'workspace-alpha'
    const libraryId = 'library-demo-1'
    await page.setViewportSize({ width, height: 844 })
    await loadDocumentGrid(page, '/documents', (path) =>
      openMockedApp(page, path, {
        authenticated: true,
        telemetryConsent: 'denied',
        documents: {
          ...documents,
          items: [items[0]!],
          batchOperation: {
            accepted: { batchOperationId: operationId, total: 1, workspaceId, libraryId },
            operation: {
              id: operationId,
              workspaceId,
              libraryId,
              operationKind: 'batch_reprocess_documents',
              status: 'failed',
              failureCode: 'source_unavailable',
              createdAt: '2026-10-01T12:00:00.000Z',
              progress: { completed: 0, failed: 1, inFlight: 0, total: 1 },
            },
          },
        },
      }),
    )
    const rows = page.getByRole('table').locator('tbody')
    const selection = rows.getByRole('checkbox')
    await selection.press('Space')
    await expect(selection).toBeChecked()
    await expect(selection).toBeFocused()
    await page.getByRole('button', { name: 'Retry selected', exact: true }).press('Enter')

    const outcome = page.locator('.bulk-progress')
    await expect(outcome).toContainText('Reprocessing failed')
    await expect(outcome).toContainText(
      'The source file is unavailable. Sync the document with its source.',
    )
    await expect(outcome.getByRole('progressbar')).toHaveCount(0)
    await expect(rows.locator('tr')).toHaveCount(1)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath(`reprocess-failure-${width}.png`) })
    await outcome.getByRole('button', { name: 'Dismiss' }).press('Enter')
    await expect(outcome).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Refresh', exact: true })).toBeFocused()
    await issues.assertClean()
  })
}

test('a partial cancellation keeps only the refused document selected until the filter changes', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page)
  await page.setViewportSize({ width: 320, height: 844 })
  await loadDocumentGrid(page, '/documents', (path) =>
    openMockedApp(page, path, {
      authenticated: true,
      telemetryConsent: 'denied',
      documents: {
        ...documents,
        items: items.slice(0, 2),
        batchCancel: {
          cancelledCount: 1,
          failedCount: 1,
          results: [
            { documentId: items[1]!.id, success: false, jobsCancelled: 0, error: 'PRIVATE' },
            { documentId: items[0]!.id, success: true, jobsCancelled: 3 },
          ],
        },
      },
    }),
  )
  const table = page.getByRole('table')
  const selectPage = table.locator('thead').getByRole('checkbox')
  await expect(selectPage).toBeEnabled()
  await selectPage.press('Space')
  const cancel = page.getByRole('button', { name: 'Cancel processing', exact: true })
  await cancel.press('Enter')
  const toast = page.locator('[data-sonner-toast]')
  for (const report of [page.locator('.bulk-progress'), toast]) {
    await expect(report).toContainText('Cancellation confirmed: 1 of 2.')
    await expect(report).toContainText('Jobs cancelled: 3. Failed: 1.')
    await expect(report).not.toContainText('PRIVATE')
  }
  for (const colorScheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme })
    await expect(page.locator('[data-sonner-toaster]')).toHaveAttribute(
      'data-sonner-theme',
      colorScheme,
    )
    const [text, background] = await toast.evaluate((element) => {
      const { color, backgroundColor } = getComputedStyle(element)
      return [color, backgroundColor] as const
    })
    expect(contrast(text, background)).toBeGreaterThanOrEqual(4.5)
  }
  await expect(cancel).toBeFocused()
  await page.keyboard.press('Alt+t')
  await expect(page.locator('[data-sonner-toaster]')).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(toast).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(cancel).toBeFocused()
  const row = (name: string) =>
    table.getByRole('row').filter({ hasText: name }).getByRole('checkbox')
  await expect(row('Row document 00.txt')).not.toBeChecked()
  await expect(row('Row document 01.txt')).toBeChecked()
  await page.getByRole('searchbox', { name: 'Search documents' }).fill('No such document')
  await expect(page.locator('.bulk-bar')).toHaveCount(0)
  await expect(page.locator('.bulk-progress')).toBeVisible()
  await issues.assertClean()
})

test('a failed batch deletion is not reported as a completed deletion', async ({ page }) => {
  const issues = watchBrowserIssues(page)
  const id = '019f8aad-86a5-7183-bb73-000000000104'
  const scope = { workspaceId: 'workspace-alpha', libraryId: 'library-demo-1' }
  await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'ru'))
  await loadDocumentGrid(page, '/documents', (path) =>
    openMockedApp(page, path, {
      authenticated: true,
      telemetryConsent: 'denied',
      documents: {
        ...documents,
        items: items.slice(0, 1),
        batchOperation: {
          accepted: { ...scope, batchOperationId: id, total: 1 },
          operation: {
            ...scope,
            id,
            operationKind: 'batch_delete_documents',
            status: 'failed',
            createdAt: '2026-10-01T12:00:00Z',
            progress: { completed: 0, failed: 1, inFlight: 0, total: 1 },
          },
        },
      },
    }),
  )
  await page.getByRole('table').locator('tbody').getByRole('checkbox').press('Space')
  await page.getByRole('button', { name: 'Удалить выбранные' }).press('Enter')
  const modal = page.getByRole('dialog', { name: 'Удалить выбранные' })
  await modal.getByRole('button', { name: 'Удалить', exact: true }).press('Enter')
  await expect(modal).toBeHidden()
  await expect(page.getByRole('button', { name: 'Обновить', exact: true })).toBeFocused()
  for (const report of [page.locator('.bulk-progress'), page.locator('[data-sonner-toast]')]) {
    await expect(report).toContainText('Не удалось удалить документы')
    await expect(report).toContainText('С ошибками: 1.')
  }
  await issues.assertClean()
})

test('the document inspector shows a safe reason when a retry is refused', async ({ page }) => {
  await loadDocumentGrid(page, '/documents', (path) =>
    openMockedApp(page, path, {
      authenticated: true,
      telemetryConsent: 'denied',
      documents: {
        ...documents,
        items: [items[0]!],
        reprocessFailure: {
          status: 409,
          body: {
            type: 'about:blank',
            title: 'Conflict',
            status: 409,
            code: 'visibility_intent_required',
            detail: 'CANARY-RAW-BACKEND-DETAIL-DO-NOT-DISPLAY',
          },
        },
      },
    }),
  )
  await page.getByRole('button', { name: /^Row document 00/ }).click()
  const retry = page
    .getByRole('dialog', { name: 'Document inspector' })
    .getByRole('button', { name: 'Reprocess', exact: true })
  await retry.click()
  const toast = page.locator('[data-sonner-toast]')
  await expect(toast).toContainText('The document needs an approved revision.')
  await expect(toast).not.toContainText('CANARY-RAW-BACKEND-DETAIL-DO-NOT-DISPLAY')
  await expect(retry).toBeVisible()
})

for (const [locale, theme, statusLabel, pausedLabel, pendingLabel] of [
  ['en', 'light', 'Status', 'Paused', 'Awaiting content'],
  ['ru', 'dark', 'Статус', 'На паузе', 'Ожидает содержимое'],
] as const) {
  for (const width of [1440, 390]) {
    test(`paused and pending rows remain keyboard-operable in ${locale} at ${width}px`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      await page.setViewportSize({ width, height: 844 })
      await page.addInitScript(
        ({ locale, theme }) => {
          localStorage.setItem('ironrag.v1.locale', locale)
          localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
        },
        { locale, theme },
      )
      await loadDocumentGrid(page, '/documents', (path) =>
        openMockedApp(page, path, {
          authenticated: true,
          telemetryConsent: 'denied',
          documents: {
            ...documents,
            items: [
              {
                ...items[0]!,
                status: 'paused',
                readiness: 'processing',
              },
              {
                ...items[1]!,
                status: 'pending_materialization',
                readiness: 'processing',
                visibilityIntentId: '019f8aad-86a5-7183-bb73-000000000101',
              },
            ],
          },
        }),
      )

      const table = page.getByRole('table')
      await expect(table.locator('tbody tr')).toHaveCount(2)
      await expect(table.getByText(pausedLabel, { exact: true })).toBeVisible()
      await expect(table.getByText(pendingLabel, { exact: true })).toBeVisible()
      const checkbox = table.locator('tbody').getByRole('checkbox').first()
      await checkbox.focus()
      await expect(checkbox).toBeFocused()
      await page.keyboard.press('Space')
      await expect(checkbox).toBeChecked()
      const all = table.locator('thead').getByRole('checkbox')
      await expect(all).toHaveAttribute('aria-checked', 'mixed')
      for (const control of [all, checkbox]) {
        await expect(control.locator('svg')).toBeVisible()
        const colors = await control.evaluate((el) => ({
          mark: getComputedStyle(el.querySelector('svg')!).stroke,
          fill: getComputedStyle(el).backgroundColor,
        }))
        expect(contrast(colors.mark, colors.fill)).toBeGreaterThanOrEqual(3)
      }
      await expect(page.locator('.bulk-bar')).toBeVisible()
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      await page.screenshot({
        path: testInfo.outputPath(`operational-statuses-${locale}-${width}.png`),
      })
      await table.getByText(pendingLabel, { exact: true }).scrollIntoViewIfNeeded()
      await expect(table.getByText(pausedLabel, { exact: true })).toBeInViewport()
      await expect(table.getByText(pendingLabel, { exact: true })).toBeInViewport()
      await page.screenshot({
        path: testInfo.outputPath(`operational-status-badges-${locale}-${width}.png`),
      })
      const filter = table
        .getByRole('columnheader', { name: new RegExp(statusLabel) })
        .locator('.pui-data-table__filter-trigger')
      await filter.focus()
      await page.keyboard.press('Enter')
      const dialog = page.getByRole('dialog', { name: statusLabel, exact: true })
      const paused = dialog.getByRole('checkbox', { name: new RegExp(`^${pausedLabel}`) })
      const pending = dialog.getByRole('checkbox', { name: new RegExp(`^${pendingLabel}`) })
      await expect(pending).toBeVisible()
      await paused.focus()
      await page.keyboard.press('Space')
      await expect(paused).toBeChecked()
      await page.keyboard.press('Escape')
      await expect(filter).toBeFocused()
      await expect(table.locator('tbody tr')).toHaveCount(1)
      await expect(table.getByText(pausedLabel, { exact: true })).toBeVisible()
      await expect(table.getByText(pendingLabel, { exact: true })).toHaveCount(0)
      const clear = page.getByRole('button', { name: new RegExp(`: ${statusLabel}$`) })
      await clear.click()
      await expect(filter).toBeFocused()
      await expect(table.locator('tbody tr')).toHaveCount(2)
      await issues.assertClean()
    })
  }
}

async function openDocumentGrid(page: Page, width: number, path: string, height = 844) {
  const issues = watchBrowserIssues(page, { readOnly: true })
  const requests: URL[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (url.pathname.endsWith('/documents')) requests.push(url)
  })
  await page.setViewportSize({ width, height })
  await loadDocumentGrid(page, path, (path) =>
    openMockedApp(page, path, {
      authenticated: true,
      telemetryConsent: 'denied',
      documents,
      libraries: ['Default Library', 'Other Library'].map((displayName, index) =>
        catalogLibrary({
          id: index === 0 ? 'library-demo-1' : 'library-demo-2',
          displayName,
          workspaceId: 'workspace-alpha',
          slug: `library-${index}`,
        }),
      ),
    }),
  )
  const table = page.getByRole('table')
  await expect(table).toBeVisible()
  return { issues, requests, table }
}

for (const theme of ['light', 'dark']) {
  for (const width of [1728, 320]) {
    test(`rows do not show through the sticky header at ${width}px in ${theme}`, async ({
      page,
    }, testInfo) => {
      await page.addInitScript((value) => {
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
      }, theme)
      const { table, issues } = await openDocumentGrid(page, width, '/documents?pageSize=200')
      await expect(table.locator('tbody tr').nth(20)).toBeVisible()
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.evaluate(() => document.fonts.ready)
      const region = page.locator('.pui-data-table__region')
      const header = table.locator('thead')
      const box = (await header.boundingBox())!
      const clip = {
        x: Math.ceil(box.x) + 14,
        y: Math.ceil(box.y) + 5,
        width: (await region.evaluate((el) => el.clientWidth)) - 28,
        height: Math.floor(box.height) - 10,
      }
      const capture = () => page.screenshot({ clip, animations: 'disabled' })
      const before = await capture()
      await region.evaluate((el) => (el.scrollTop = 64))
      await expect.poll(() => region.evaluate((el) => el.scrollTop)).toBe(64)
      await page.screenshot({ path: testInfo.outputPath(`scrolled-${width}-${theme}.png`) })
      const after = await capture()
      if (!after.equals(before)) {
        await testInfo.attach('before', { body: before, contentType: 'image/png' })
        await testInfo.attach('after', { body: after, contentType: 'image/png' })
      }
      expect(after.equals(before)).toBe(true)
      await issues.assertClean()
    })
  }
}

for (const [width, height] of [
  [1440, 1050],
  [390, 844],
  [320, 740],
] as const) {
  test(`documents scroll inside the available page area at ${width}px`, async ({
    page,
  }, testInfo) => {
    const { issues, table } = await openDocumentGrid(page, width, '/documents?pageSize=25', height)
    await expect(table.locator('tbody tr')).toHaveCount(25)
    const region = page.locator('.pui-data-table__region')
    const pager = page.locator('.data-grid__pagination')
    const next = pager.getByRole('button', { name: 'Next', exact: true })
    const previous = pager.getByRole('button', { name: 'Previous', exact: true })
    await expect(next).toBeInViewport()
    await expect(previous).toBeInViewport()
    const [nextBox, previousBox] = await Promise.all([next.boundingBox(), previous.boundingBox()])
    expect(nextBox!.y).toBe(previousBox!.y)
    const geometry = await region.evaluate((el) => {
      const main = el.closest('main')!
      const inner = el.closest('.page-content__inner')!
      const pager = el.closest('.data-grid')!.querySelector('.data-grid__pagination')!
      const header = el.querySelector('thead')!
      const pageBottom = main.getBoundingClientRect().bottom
      const contentBottom = pageBottom - parseFloat(getComputedStyle(inner).paddingBlockEnd)
      const headerTop = header.getBoundingClientRect().top
      el.scrollTop = el.scrollHeight
      return {
        regionHeight: el.clientHeight,
        footerSpace: Math.round(contentBottom - pager.getBoundingClientRect().bottom),
        pageOverflow: main.scrollHeight - main.clientHeight,
        pageWidth: document.documentElement.scrollWidth,
        scrolled: el.scrollTop,
        stickyHeaderOffset: Math.round(header.getBoundingClientRect().top - headerTop),
      }
    })
    await testInfo.attach('layout', {
      body: JSON.stringify(geometry),
      contentType: 'application/json',
    })
    expect(geometry.footerSpace).toBeGreaterThanOrEqual(-1)
    expect(geometry.footerSpace).toBeLessThanOrEqual(1)
    expect(geometry.pageOverflow).toBeLessThanOrEqual(1)
    expect(geometry.pageWidth).toBe(width)
    expect(geometry.scrolled).toBeGreaterThan(0)
    expect(geometry.stickyHeaderOffset).toBe(0)
    await expect(next).toBeInViewport()
    await next.click()
    await expect(table.getByText('Needle document.pdf', { exact: true })).toBeVisible()
    await expect(previous).toBeInViewport()
    await previous.click()
    await expect(table.locator('tbody tr')).toHaveCount(25)
    await expect.poll(() => region.evaluate((el) => el.scrollTop)).toBe(0)
    await page.screenshot({ path: testInfo.outputPath(`full-height-${width}.png`) })
    if (width === 320) {
      await page.addStyleTag({ content: 'html { font-size: 200%; }' })
      await next.focus()
      await expect(next).toBeFocused()
      await expect(next).toBeInViewport()
      const positions = await pager.evaluate((element) => {
        const grid = element.closest('.data-grid')!
        const toolbar = grid.querySelector('.pui-data-table__toolbar')!
        const bounds = toolbar.getBoundingClientRect()
        const region = grid.querySelector('.pui-data-table__region')!.getBoundingClientRect()
        return {
          toolbarFits: Array.from(toolbar.children).every((child) => {
            const rect = child.getBoundingClientRect()
            return rect.top >= bounds.top && rect.bottom <= bounds.bottom
          }),
          toolbarAboveTable: bounds.bottom <= region.top,
          pagerBelowTable: region.bottom <= element.getBoundingClientRect().top,
        }
      })
      expect(positions).toEqual({
        toolbarFits: true,
        toolbarAboveTable: true,
        pagerBelowTable: true,
      })
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      await page.keyboard.press('Escape')
      const size = pager.getByRole('combobox', { name: 'Rows per page' })
      await expectSelectToFit(size)
      await size.press('Enter')
      await page.keyboard.press('End')
      const largest = page.getByRole('option', { name: '200', exact: true })
      await expect(largest).toBeFocused()
      await expect(largest).toBeInViewport({ ratio: 1 })
      await page.keyboard.press('Escape')
      await expect(size).toBeFocused()
      await expect(size).toHaveText('25')
      await page.screenshot({ path: testInfo.outputPath('page-navigation-at-200-percent.png') })
    }
    await issues.assertClean()
  })
}

test.describe('document grid on touch screens', () => {
  test.use({ hasTouch: true })
  for (const theme of ['light', 'dark'] as const) {
    test(`keeps a row checkbox below the narrow column header on a short screen in ${theme}`, async ({
      page,
    }, testInfo) => {
      await page.addInitScript((value) => {
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
      }, theme)
      const { table, issues } = await openDocumentGrid(page, 320, '/documents', 568)
      await page.getByRole('button', { name: 'Columns', exact: true }).click()
      const columns = page.getByRole('dialog', { name: 'Columns' })
      await columns.getByRole('spinbutton', { name: 'Width of Name column' }).fill('80')
      await page.keyboard.press('Escape')
      const header = table.getByRole('columnheader', { name: /^Name/ })
      await expect.poll(() => header.evaluate((el) => el.getBoundingClientRect().width)).toBe(80)
      const checkbox = table.locator('tbody label').first().getByRole('checkbox')
      await checkbox.focus()
      await expect(checkbox).toBeFocused()
      await expect(checkbox).toBeInViewport({ ratio: 1 })
      await expect
        .poll(() =>
          checkbox.evaluate((el) => {
            const rect = el.getBoundingClientRect()
            const header = el.closest('table')!.tHead!.getBoundingClientRect()
            const region = el.closest('[role="region"]')!.getBoundingClientRect()
            return Math.min(rect.top - header.bottom, region.bottom - rect.bottom)
          }),
        )
        .toBeGreaterThanOrEqual(3)
      await page.screenshot({ path: testInfo.outputPath('narrow-name-checkbox.png') })
      await issues.assertClean()
    })
  }

  test('keeps the focused checkbox in view when bulk actions move the table', async ({ page }) => {
    await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'ru'))
    const { table, issues } = await openDocumentGrid(page, 320, '/documents', 568)
    const target = table.locator('tbody label').first()
    const checkbox = target.getByRole('checkbox')
    await checkbox.press('Space')
    await expect(checkbox).toBeChecked()
    await expect(checkbox).toBeFocused()
    await expect(target).toBeInViewport({ ratio: 1 })
    await page.keyboard.press('Escape')
    await expect(checkbox).not.toBeChecked()
    await expect(checkbox).toBeFocused()
    await expect(target).toBeInViewport({ ratio: 1 })
    await issues.assertClean()
  })

  test('keeps only useful controls when changing the page size or finding a single row', async ({
    page,
  }, testInfo) => {
    await page.addInitScript(() => {
      localStorage.setItem('ironrag.v1.locale', 'ru')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
    })
    const { table, issues } = await openDocumentGrid(page, 320, '/documents?pageSize=50')
    const pager = page.locator('.data-grid__pagination')
    const size = pager.getByRole('combobox', { name: 'Строк на странице' })
    const next = pager.getByRole('button', { name: 'Вперёд' })
    const previous = pager.getByRole('button', { name: 'Назад' })
    const rows = table.locator('tbody tr')
    await expect(rows).toHaveCount(31)
    await expect(page.getByText('31 строка', { exact: true })).toBeVisible()
    await expect(page.getByText('1–31 из 31')).toHaveCount(0)
    await expect(pager.getByRole('button')).toHaveCount(0)
    await expectSelectToFit(size)
    await page.screenshot({ path: testInfo.outputPath('single-page-320.png') })
    await size.press('Enter')
    await expect(page.getByRole('option', { name: '50' })).toBeFocused()
    await page.keyboard.press('ArrowUp')
    await page.keyboard.press('Enter')
    await expect(rows).toHaveCount(25)
    await expect(size).toBeFocused()
    await expect(page).toHaveURL(/[?&]pageSize=25/)
    await expect(page.getByText('31 строка', { exact: true })).toHaveCount(0)
    for (const control of [size, previous, next]) {
      await expect(control).toBeInViewport({ ratio: 1 })
      const rect = await control.boundingBox()
      expect(rect!.height).toBeGreaterThanOrEqual(44)
      expect(rect!.width).toBeGreaterThanOrEqual(44)
    }
    expect((await size.boundingBox())!.y).toBe((await next.boundingBox())!.y)
    await page.screenshot({ path: testInfo.outputPath('multi-page-320.png') })
    await next.tap()
    await expect(page.getByText('26–31 из 31')).toBeVisible()
    await expect(next).toBeDisabled()
    await previous.tap()
    await expect(page.getByText('1–25 из 31')).toBeVisible()
    await size.tap()
    await page.getByRole('option', { name: '50' }).tap()
    await expect(rows).toHaveCount(31)
    await expect(next).toHaveCount(0)
    const search = page.getByRole('searchbox').first()
    await search.fill('Needle')
    await expect(table.getByText('Needle document.pdf')).toBeVisible()
    await expect(pager).toHaveCount(0)
    await search.clear()
    await expect(rows).toHaveCount(31)
    await expect(size).toHaveText('50')
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320)
    await issues.assertClean()
  })
})

test('a linked filter temporarily reveals a hidden column and returns focus to the grid', async ({
  page,
}) => {
  const { table, issues } = await openDocumentGrid(page, 320, '/documents?pageSize=25')
  await page.getByRole('button', { name: 'Columns', exact: true }).click()
  const dialog = page.getByRole('dialog', { name: 'Columns' })
  await dialog.getByRole('checkbox', { name: 'Show Status column' }).click()
  await dialog.getByRole('button', { name: 'Pin Name column' }).click()
  await expect(dialog.getByRole('status')).toContainText('Not enough space')
  await dialog.getByRole('spinbutton', { name: 'Width of Name column' }).fill('80')
  await expect(dialog.getByRole('status')).toHaveCount(0)
  await page.keyboard.press('Escape')
  const title = table.locator('tbody tr').first().locator('.cell-title')
  expect(
    await title.evaluate(
      (el) => el.getBoundingClientRect().right <= el.closest('td')!.getBoundingClientRect().right,
    ),
  ).toBe(true)
  const status = table.getByRole('columnheader', { name: /Status/ })
  await expect(status).toHaveCount(0)
  const linked = new URL(page.url())
  linked.searchParams.set('status', 'failed')
  await loadDocumentGrid(page, linked.href, (path) => page.goto(path))
  await expect(status).toBeVisible()
  await page.getByRole('button', { name: 'Clear column: Status' }).press('Enter')
  await expect(status).toHaveCount(0)
  await expect(page.locator('.pui-data-table__region')).toBeFocused()
  await loadDocumentGrid(page, linked.href, (path) => page.goto(path))
  await status.getByRole('button', { name: /Values in Status/ }).click()
  await page
    .getByRole('dialog', { name: 'Status', exact: true })
    .getByRole('checkbox', { name: /^Failed/ })
    .press('Space')
  await expect(status).toHaveCount(0)
  await expect(page.locator('.pui-data-table__region')).toBeFocused()
  await issues.assertClean()
})

test('moving unpinned columns on a phone preserves the preferred pin when space returns', async ({
  page,
}) => {
  const { table, issues } = await openDocumentGrid(page, 320, '/documents')
  await page.getByRole('button', { name: 'Columns', exact: true }).click()
  const dialog = page.getByRole('dialog', { name: 'Columns' })
  await dialog.getByRole('button', { name: 'Pin Name column' }).click()
  await dialog.getByRole('button', { name: 'Pin Type column' }).click()
  const pinned = table.locator('thead th[data-pinned]')
  await expect(pinned).toHaveAccessibleName(/Type/)
  await dialog.getByRole('button', { name: 'Move Uploaded column earlier' }).click()
  await page.keyboard.press('Escape')
  await page.setViewportSize({ width: 360, height: 844 })
  await expect(pinned).toHaveAccessibleName(/Name/)
  await expect(
    table.locator('thead th:not(.pui-data-table__selection)').nth(2),
  ).toHaveAccessibleName(/Uploaded/)
  await issues.assertClean()
})

test('swapping visible pins keeps a skipped wider pin out of the group', async ({ page }) => {
  const { table, issues } = await openDocumentGrid(page, 452, '/documents')
  await page.getByRole('button', { name: 'Columns', exact: true }).click()
  const dialog = page.getByRole('dialog', { name: 'Columns' })
  for (const name of ['Name', 'Type', 'Size']) {
    await dialog.getByRole('button', { name: `Pin ${name} column` }).click()
  }
  const pinned = table.locator('thead th[data-pinned]')
  await expect(pinned).toHaveCount(2)
  await expect(pinned.first()).toHaveAccessibleName(/Name/)
  await expect(pinned.last()).toHaveAccessibleName(/Size/)
  await dialog.getByRole('button', { name: 'Move Name column later' }).click()
  await page.keyboard.press('Escape')
  await expect(pinned.first()).toHaveAccessibleName(/Size/)
  await expect(pinned.last()).toHaveAccessibleName(/Name/)
  await issues.assertClean()
})

test('a linked document status is selected and can be cleared from the grid', async ({ page }) => {
  const { table, issues } = await openDocumentGrid(
    page,
    1280,
    '/documents?status=failed&pageSize=25',
  )
  const trigger = table.getByRole('button', { name: 'Values in Status (1)' })
  await expect(table.getByText('Row document 01.txt', { exact: true })).toBeVisible()
  await expect(page.locator('.data-grid__pagination')).toHaveCount(0)
  await expect(table.getByText('Row document 28.txt', { exact: true })).toHaveCount(0)
  await trigger.click()
  const dialog = page.getByRole('dialog', { name: 'Status', exact: true })
  await expect(dialog.getByRole('checkbox', { name: /^Failed/ })).toBeChecked()
  // The facet excludes its own active filter so the caller can widen the set.
  await expect(dialog.getByRole('checkbox', { name: /^Ready/ })).not.toBeChecked()
  await page.keyboard.press('Escape')
  await page.getByRole('button', { name: 'Clear column: Status' }).click()
  await expect(page).not.toHaveURL(/[?&]status=/)
  await expect(table.getByText('Row document 28.txt', { exact: true })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Next', exact: true })).toBeEnabled()
  await issues.assertClean()
})

for (const locale of ['ru', 'en'] as const) {
  test(`document headers, dates and exact costs fit the full grid in ${locale}`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width: 1854, height: 1195 })
    await page.addInitScript((lang) => localStorage.setItem('ironrag.v1.locale', lang), locale)
    const cost = '0.00272187'
    await loadDocumentGrid(page, '/documents?sort=pipeline_time%3Adesc', (path) =>
      openMockedApp(page, path, {
        authenticated: true,
        telemetryConsent: 'denied',
        documents: { ...documents, items: items.map((item) => ({ ...item, cost })) },
      }),
    )
    const table = page.locator('.pui-data-table__table')
    const firstRow = table.locator('tbody tr').first()
    const price = firstRow.getByRole('cell', { name: `$${cost}`, exact: true })
    const dates = firstRow.getByRole('cell').filter({ hasText: /^\d{2}[./]\d{2}[./]\d{4},/ })
    await expect(price).toBeVisible()
    await expect(dates).toHaveCount(2)
    await expect(
      table.getByRole('columnheader', { name: locale === 'ru' ? /Длительность/ : /Duration/ }),
    ).toHaveAttribute('aria-sort', 'descending')
    await expect(
      table.getByRole('columnheader', {
        name: locale === 'ru' ? 'Повторная обработка' : 'Reprocess',
      }),
    ).toBeVisible()
    await page.evaluate(() => document.fonts.ready)
    await expect
      .poll(() => table.evaluate((el) => el.clientWidth - el.parentElement!.clientWidth))
      .toBe(0)
    for (const [width, scale] of [
      [1854, 100],
      [320, 100],
      [320, 200],
    ] as const) {
      await page.setViewportSize({ width, height: 1195 })
      if (scale === 200) await page.addStyleTag({ content: 'html {font-size:200%}' })
      await expect
        .poll(() =>
          price.or(dates).evaluateAll((cells) =>
            cells.map((cell) => {
              const range = document.createRange()
              range.selectNodeContents(cell.querySelector('time') ?? cell)
              return range.getClientRects().length
            }),
          ),
        )
        .toEqual([1, 1, 1])
      if (width === 320) await price.scrollIntoViewIfNeeded()
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      const broken = await table.locator('.pui-data-table__heading').evaluateAll((headings) =>
        headings
          .filter((heading) => {
            const { left, right, top } = heading.getBoundingClientRect()
            return Array.from(heading.children).some((control) => {
              const box = control.getBoundingClientRect()
              return box.left < left - 1 || box.right > right + 1 || box.top > top + 1
            })
          })
          .map((heading) => heading.textContent),
      )
      expect(broken).toEqual([])
      await page.screenshot({
        path: testInfo.outputPath(`document-columns-${locale}-${width}-${scale}.png`),
      })
    }
    await issues.assertClean()
  })
}

test('a linked sort stays in the last document header and remains reachable on a phone', async ({
  page,
}, testInfo) => {
  const { table, issues } = await openDocumentGrid(page, 320, '/documents?sort=finished_at%3Adesc')
  const region = page.locator('.pui-data-table__region')
  await expect(region).toHaveAttribute('data-overflow-end', '')
  await expect(region).not.toHaveAttribute('data-overflow-start', '')
  const finished = table.getByRole('columnheader', { name: /Finished/ })
  await expect(finished).toHaveAttribute('aria-sort', 'descending')
  const toolbar = page.locator('.pui-data-table__toolbar')
  await expect(toolbar.getByRole('button')).toHaveAccessibleName('Columns')
  const sort = finished.getByRole('button', { name: /Clear sort/ })
  await sort.focus()
  await expect(sort).toBeInViewport({ ratio: 1 })
  await page.keyboard.press('Tab')
  const filter = finished.getByRole('button', { name: /Values in Finished/ })
  await expect(filter).toBeFocused()
  await expect(filter).toBeInViewport({ ratio: 1 })
  await expect(region).toHaveAttribute('data-overflow-start', '')
  await page.screenshot({ path: testInfo.outputPath('finished-at-320.png') })
  await region.evaluate((el) => {
    el.scrollLeft = el.scrollWidth
  })
  await expect(region).not.toHaveAttribute('data-overflow-end', '')
  await filter.press('Enter')
  await expect(page.getByRole('dialog', { name: 'Finished' })).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(filter).toBeFocused()
  await sort.press('Enter')
  await expect(finished).not.toHaveAttribute('aria-sort')
  await expect(page).not.toHaveURL(/[?&]sort=/)
  await expect(toolbar.getByRole('button')).toHaveAccessibleName('Columns')
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320)
  await page.setViewportSize({ width: 1920, height: 900 })
  await expect(region).not.toHaveAttribute('data-overflow-start', '')
  await expect(region).not.toHaveAttribute('data-overflow-end', '')
  await issues.assertClean()
})

async function filterByPipelineTime(page: Page, table: Locator) {
  await table.getByRole('button', { name: /^Values in Duration/ }).click()
  const filter = page.getByRole('dialog', { name: 'Duration', exact: true })
  await filter.getByRole('searchbox', { name: 'Search values', exact: true }).fill('1m 30s')
  const duration = filter.getByRole('checkbox', { name: /^1m 30s/ })
  await expect(duration).toBeVisible()
  await expect(filter.getByRole('checkbox')).toHaveCount(1)
  await duration.click()
  await expect(duration).toBeChecked()
  await page.keyboard.press('Escape')
  await expect(table.locator('tbody tr')).toHaveCount(1)
}

test('the uploaded column cycles both directions before returning to the server default', async ({
  page,
}) => {
  const { table, requests, issues } = await openDocumentGrid(page, 1280, '/documents?pageSize=25')
  const uploaded = table.getByRole('columnheader', { name: /Uploaded/ })
  await expect(uploaded).not.toHaveAttribute('aria-sort')
  for (const [label, direction, order] of [
    ['Sort ascending', 'ascending', 'asc'],
    ['Sort descending', 'descending', 'desc'],
  ] as const) {
    await uploaded.getByRole('button', { name: `Uploaded: ${label}` }).click()
    await expect(uploaded).toHaveAttribute('aria-sort', direction)
    await expect
      .poll(() =>
        requests.some(
          (url) =>
            url.searchParams.get('sortBy') === 'uploaded_at' &&
            url.searchParams.get('sortOrder') === order,
        ),
      )
      .toBe(true)
  }
  await uploaded.getByRole('button', { name: 'Uploaded: Clear sort' }).click()
  await expect(page).not.toHaveURL(/[?&]sort=/)
  await expect(uploaded).not.toHaveAttribute('aria-sort')
  await expect(uploaded.getByRole('button', { name: 'Uploaded: Sort ascending' })).toBeVisible()
  await issues.assertClean()
})

for (const width of [1728, 320]) {
  test(`jump to the last document page and back at ${width}px`, async ({ page }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: 844 })
    await page.addInitScript(() => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
      localStorage.setItem('ironrag.v1.locale', 'ru')
    })
    await loadDocumentGrid(page, '/documents?pageSize=200', (path) =>
      openMockedApp(page, path, {
        authenticated: true,
        telemetryConsent: 'denied',
        documents: { ...documents, items: largeList },
      }),
    )
    const pager = page.locator('.data-grid__pagination')
    const count = page.locator('.data-grid__count')
    const number = (page: number) => pager.getByRole('button', { name: `Страница ${page}` })
    await expect(number(1)).toHaveAttribute('aria-current', 'page')
    await expect(pager).toBeInViewport({ ratio: 1 })
    await number(6).click()
    await expect(number(6)).toHaveAttribute('aria-current', 'page')
    await expect(page.locator('tbody tr')).toHaveCount(158)
    await expect(count).toHaveText('1 001–1 158 из 1 158')
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath(`last-page-${width}.png`) })
    const previous = pager.getByRole('button', { name: 'Назад', exact: true })
    await previous.press('Enter')
    await expect(number(5)).toHaveAttribute('aria-current', 'page')
    await expect(count).toHaveText('801–1 000 из 1 158')
    await expect(previous).toBeFocused()
    const region = page.locator('.pui-data-table__region')
    const horizontal = await region.evaluate((element) => {
      element.scrollTop = 70
      const left = Math.min(30, element.scrollWidth - element.clientWidth)
      element.scrollLeft = left
      return left
    })
    await expect.poll(() => region.evaluate((element) => element.scrollTop)).toBe(70)
    await page.screenshot({ path: testInfo.outputPath(`scrolled-page-${width}.png`) })
    await number(1).press('Enter')
    await expect(number(1)).toHaveAttribute('aria-current', 'page')
    await expect(number(1)).toBeFocused()
    await expect(page.locator('tbody tr')).toHaveCount(200)
    await expect
      .poll(() =>
        region.evaluate((element) => ({ top: element.scrollTop, left: element.scrollLeft })),
      )
      .toEqual({ top: 0, left: horizontal })
    await page.screenshot({ path: testInfo.outputPath(`returned-page-${width}.png`) })
    await issues.assertClean()
  })
}

test('document cursor paging preserves active search, sort and selected IDs', async ({ page }) => {
  const { table, requests, issues } = await openDocumentGrid(page, 1280, '/documents?pageSize=25')
  const search = page.getByRole('searchbox').first()
  const name = table.getByRole('columnheader', { name: /^Name/ })
  await search.fill('Row document')
  await name.getByRole('button', { name: /Sort ascending/ }).click()
  await expect(name).toHaveAttribute('aria-sort', 'ascending')

  const selected = table.getByRole('checkbox', { name: 'Select row Row document 00.txt' })
  await selected.check()
  await expect(page.getByText('1 selected', { exact: true })).toBeVisible()
  const next = page.getByRole('button', { name: 'Next', exact: true })
  const previous = page.getByRole('button', { name: 'Previous', exact: true })
  await next.click()
  await expect(table.getByText('Row document 25.txt', { exact: true })).toBeVisible()
  await expect(next).toBeFocused()
  await expect(selected).toHaveCount(0)
  await expect(page.getByText('1 selected', { exact: true })).toBeVisible()
  expect(
    requests.some(
      (url) =>
        url.searchParams.has('cursor') &&
        url.searchParams.get('search') === 'Row document' &&
        url.searchParams.get('sortBy') === 'file_name' &&
        url.searchParams.get('sortOrder') === 'asc',
    ),
  ).toBe(true)

  await previous.click()
  await expect(selected).toBeChecked()
  await expect(search).toHaveValue('Row document')
  await expect(name).toHaveAttribute('aria-sort', 'ascending')
  await expect(previous).toBeDisabled()
  await expect(previous).toBeFocused()
  await issues.assertClean()
})

const expenseScenarios: {
  name: string
  costSummaries?: DocumentsMockConfig['costSummaries']
  totals: Record<'en' | 'ru', [string, string]>
}[] = [
  {
    name: 'unknown',
    totals: {
      en: ['Unknown', 'Unknown'],
      ru: ['Неизвестна', 'Неизвестна'],
    },
  },
  {
    name: 'long mixed-currency',
    costSummaries: {
      library: {
        costCoverage: 'partial',
        costRollupFreshness: 'current',
        currencyCode: 'USD',
        documentCount: items.length,
        providerCallCount: 9,
        totalCost: '9007199254740993.125000',
        unpricedProviderCallCount: 3,
      },
      workspace: {
        costCoverage: 'complete',
        costRollupFreshness: 'current',
        currencyCode: 'CAD',
        documentCount: items.length,
        libraryCount: 1,
        providerCallCount: 10,
        totalCost: '123456789012345678.123456',
        unpricedProviderCallCount: 0,
      },
    },
    totals: {
      en: ['≥ USD 9,007,199,254,740,993.13', 'CAD 123,456,789,012,345,678.12'],
      ru: ['≥ 9 007 199 254 740 993,13 USD', '123 456 789 012 345 678,12 CAD'],
    },
  },
]

for (const [locale, label, deleteSelected, cancel] of [
  ['en', 'Clear selection', 'Delete selected', 'Cancel'],
  ['ru', 'Снять выделение', 'Удалить выбранные', 'Отменить'],
] as const) {
  test(`selection reset is named and keyboard-operable in ${locale}`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.addInitScript((value) => localStorage.setItem('ironrag.v1.locale', value), locale)
    await loadDocumentGrid(page, '/documents', (path) =>
      openMockedApp(page, path, { authenticated: true, documents }),
    )
    const checkbox = page.getByRole('table').locator('tbody').getByRole('checkbox').first()
    for (const width of [1280, 390, 320]) {
      await page.setViewportSize({ width, height: 844 })
      await checkbox.check()
      const bulk = page.locator('.bulk-bar')
      const clear = bulk.getByRole('button', { name: label, exact: true })
      for (const action of await bulk.getByRole('button').all()) {
        await expect(action).toHaveAccessibleName(/\S/u)
        await expect(action).toBeInViewport({ ratio: 1 })
        expect(
          await action.evaluate((el) => el.getBoundingClientRect().height),
        ).toBeLessThanOrEqual(44)
      }
      const remove = bulk.getByRole('button', { name: deleteSelected })
      await remove.press('Enter')
      const dialog = page.getByRole('dialog', { name: deleteSelected })
      await expect(dialog.getByRole('button', { name: cancel })).toBeFocused()
      await page.keyboard.press('Escape')
      await expect(dialog).toBeHidden()
      await expect(remove).toBeFocused()
      await expect(checkbox).toBeChecked()
      await clear.focus()
      await expect(clear).toBeFocused()
      await page.screenshot({ path: testInfo.outputPath(`selection-${locale}-${width}.png`) })
      await page.keyboard.press('Enter')
      await expect(bulk).toHaveCount(0)
      await expect(
        page.getByRole('button', { name: locale === 'ru' ? 'Обновить' : 'Refresh', exact: true }),
      ).toBeFocused()
      await expect(checkbox).not.toBeChecked()
    }
    await issues.assertClean()
  })

  for (const scenario of expenseScenarios) {
    test(`${scenario.name} expense totals stay exact and reachable in ${locale}`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      await page.addInitScript((value) => localStorage.setItem('ironrag.v1.locale', value), locale)
      await loadDocumentGrid(page, '/documents', (path) =>
        openMockedApp(page, path, {
          authenticated: true,
          documents: {
            ...documents,
            ...(scenario.costSummaries ? { costSummaries: scenario.costSummaries } : {}),
          },
        }),
      )
      const strip = page.locator('.cost-strip')
      const cells = strip.locator('.cost-strip__item')
      await expect(cells.locator('strong')).toHaveText(scenario.totals[locale])
      if (scenario.costSummaries) {
        for (const [index, exact] of [
          /9007199254740993\.125000 USD · 3 /,
          /123456789012345678\.123456 CAD$/,
        ].entries()) {
          const cell = cells.nth(index)
          expect(await cell.getAttribute('title')).toBeNull()
          await cell.focus()
          await expect(page.getByRole('tooltip')).toHaveText(exact)
          await page.keyboard.press('Enter')
          await expect(page.getByRole('dialog')).toHaveText(exact)
          await expect(page.getByRole('tooltip')).toHaveCount(0)
          await page.keyboard.press('Escape')
          await expect(cell).toBeFocused()
          await expect(page.getByRole('tooltip')).toHaveCount(0)
          await cell.hover()
          await expect(page.getByRole('tooltip')).toHaveText(exact)
          await page.keyboard.press('Escape')
          await expect(page.getByRole('tooltip')).toHaveCount(0)
        }
      } else {
        await expect(strip.getByRole('button')).toHaveCount(0)
      }
      for (const width of [1280, 390, 320]) {
        await page.setViewportSize({ width, height: 844 })
        expect(await strip.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(0)
        for (const cell of await cells.all()) {
          await expect(cell).toBeInViewport({ ratio: 1 })
        }
        await strip.screenshot({ path: testInfo.outputPath(`expenses-${locale}-${width}.png`) })
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      }
      await issues.assertClean()
    })
  }
}

for (const [viewport, width] of [
  ['desktop', 1280],
  ['mobile', 390],
] as const) {
  test(`documents preserve rapid facet selections before navigation renders on ${viewport}`, async ({
    page,
  }, testInfo) => {
    const { requests, table } = await openDocumentGrid(page, width, '/documents?pageSize=25')
    const typeFilter = table.getByRole('button', { name: /^Values in Type/ })
    await typeFilter.click()
    const filter = page.getByRole('dialog', { name: 'Type', exact: true })
    const pdf = filter.getByRole('checkbox', { name: /^application\/pdf/ })
    const plain = filter.getByRole('checkbox', { name: /^text\/plain/ })
    await expect(pdf).toBeVisible()
    await expect(plain).toBeVisible()
    // One browser task prevents a render between the two genuine DOM click events.
    await filter.evaluate((dialog) => {
      for (const value of ['application/pdf', 'text/plain']) {
        const label = [...dialog.querySelectorAll('fieldset label')].find((label) =>
          label.textContent?.startsWith(value),
        )
        const option = label?.querySelector<HTMLElement>('[role="checkbox"]')
        if (!option) throw new Error(`Missing facet option: ${value}`)
        option.click()
      }
    })
    await expect(pdf).toBeChecked()
    await expect(plain).toBeChecked()
    await expect
      .poll(() =>
        requests.some((url) => {
          const filters = JSON.parse(url.searchParams.get('filters') ?? '{}') as {
            fileType?: string[]
          }
          return (
            filters.fileType?.includes('application/pdf') && filters.fileType.includes('text/plain')
          )
        }),
      )
      .toBe(true)
    await page.screenshot({
      path: testInfo.outputPath(`rapid-facets-${viewport}.png`),
      fullPage: true,
    })
    await page.keyboard.press('Escape')
    const selectedUrl = page.url()
    const reloadedList = await loadDocumentGrid(page, selectedUrl, () => page.reload())
    const reloadedFilters = JSON.parse(reloadedList.searchParams.get('filters') ?? '{}') as {
      fileType?: string[]
    }
    expect(reloadedFilters.fileType).toEqual(
      expect.arrayContaining(['application/pdf', 'text/plain']),
    )
    await expect(table).toBeVisible()
    expect(page.url()).toBe(selectedUrl)
    await typeFilter.click()
    await expect(pdf).toBeChecked()
    await expect(plain).toBeChecked()
  })
  test(`documents keep server-wide typed search on ${viewport}`, async ({ page }) => {
    const { issues, requests, table } = await openDocumentGrid(
      page,
      width,
      '/documents?pageSize=25&snapshotAt=2020-01-01T00%3A00%3A00Z',
    )
    await expect(table.getByText('Needle document.pdf', { exact: true })).toHaveCount(0)
    const search = page.getByRole('searchbox').first()
    await expect(search).toBeVisible()
    await search.fill('2037')
    await expect(table.getByText('Needle document.pdf', { exact: true })).toBeVisible()
    await expect(page).toHaveURL(/snapshotAt=2026-10-01/)
    expect(
      requests.some(
        (url) => url.searchParams.get('search') === '2037' && !url.searchParams.has('snapshotAt'),
      ),
    ).toBe(true)
    expect(requests.some((url) => url.searchParams.get('search') === '2037')).toBe(true)
    for (const [term, kind] of [
      ['1.5 KB', 'fileSize'],
      ['1m 30s', 'pipelineTime'],
      ['04/02/2037', 'date'],
    ] as const) {
      await search.fill(term)
      await expect(table.getByText('Needle document.pdf', { exact: true })).toBeVisible()
      await expect(table.locator('tbody tr')).toHaveCount(1)
      await expect
        .poll(() =>
          requests.some((url) => {
            const ranges = JSON.parse(url.searchParams.get('searchRanges') ?? '{}') as Record<
              string,
              unknown
            >
            return url.searchParams.get('search') === term && Boolean(ranges[kind])
          }),
        )
        .toBe(true)
    }
    await search.fill('$99.125')
    await expect(table.getByText('Needle document.pdf', { exact: true })).toBeVisible()
    await expect(table.locator('tbody tr')).toHaveCount(1)
    await expect
      .poll(() =>
        requests.some(
          (url) =>
            url.searchParams.get('search') === '$99.125' &&
            url.searchParams.get('normalizedSearch') === '99.125',
        ),
      )
      .toBe(true)
    await search.fill('')
    await expect(table.getByText('Needle document.pdf', { exact: true })).toHaveCount(0)
    await issues.assertClean()
  })

  test(`documents keep server-wide sort and multi-value filters on ${viewport}`, async ({
    page,
  }) => {
    const { issues, requests, table } = await openDocumentGrid(
      page,
      width,
      '/documents?pageSize=25',
    )
    const nameHeader = table.getByRole('columnheader', { name: /Name|Document/i }).first()
    const toolbar = page.locator('.pui-data-table__toolbar')
    await expect(toolbar.getByRole('searchbox', { name: 'Search documents' })).toBeVisible()
    await expect(toolbar.getByRole('button')).toHaveAccessibleName('Columns')
    await nameHeader.getByRole('button', { name: /Sort ascending/ }).click()
    await expect(nameHeader).toHaveAttribute('aria-sort', 'ascending')
    await expect(toolbar.getByRole('button')).toHaveAccessibleName('Columns')
    await expect(table.getByRole('row').nth(1)).toContainText('Needle document.pdf')
    expect(
      requests.some(
        (url) =>
          url.searchParams.get('sortBy') === 'file_name' &&
          url.searchParams.get('sortOrder') === 'asc',
      ),
    ).toBe(true)

    const typeFilter = table.getByRole('button', { name: /^Values in Type/ })
    await typeFilter.click()
    const filter = page.getByRole('dialog', { name: 'Type', exact: true })
    const filterBounds = await filter.boundingBox()
    expect(filterBounds).not.toBeNull()
    expect(filterBounds!.y).toBeGreaterThanOrEqual(0)
    expect(Math.round(filterBounds!.y + filterBounds!.height)).toBeLessThanOrEqual(
      page.viewportSize()!.height,
    )
    const pdf = filter.getByRole('checkbox', { name: /^application\/pdf/ })
    const plain = filter.getByRole('checkbox', { name: /^text\/plain/ })
    await pdf.click()
    await expect(pdf).toBeChecked()
    // Choosing the first value leaves the filter open while the rows reload.
    await expect(filter).toBeVisible()
    await plain.click()
    await expect(plain).toBeChecked()
    await page.keyboard.press('Escape')
    await expect
      .poll(() =>
        requests.some((url) => {
          const filters = JSON.parse(url.searchParams.get('filters') ?? '{}') as {
            fileType?: string[]
          }
          return filters.fileType?.length === 2
        }),
      )
      .toBe(true)
    await expect(page).toHaveURL(/snapshotAt=2026-10-01/)
    const restoreUrl = page.url()
    await loadDocumentGrid(page, restoreUrl, () => page.reload())
    await expect(table.getByText('Needle document.pdf', { exact: true })).toBeVisible()
    expect(page.url()).toBe(restoreUrl)
    await typeFilter.click()
    await expect(pdf).toBeChecked()
    await expect(plain).toBeChecked()
    await page.keyboard.press('Escape')
    await expect(table.getByRole('button', { name: /^Values in Cost/ })).toBeVisible()
    await expect(table.getByRole('row').nth(1)).toContainText('$99.125')
    await expect(table.getByRole('row').nth(1)).toContainText('1m 30s')
    await filterByPipelineTime(page, table)
    await issues.assertClean()
  })

  test(`documents reset selection and refresh snapshot across libraries on ${viewport}`, async ({
    page,
  }, testInfo) => {
    const { issues, requests, table } = await openDocumentGrid(
      page,
      width,
      '/documents?pageSize=25&sort=file_name%3Aasc',
    )
    await filterByPipelineTime(page, table)
    // Library changes are not a page change: selections and inspector state
    // must not cross scopes, even when the new scope has matching row ids.
    await table.locator('tbody').getByRole('checkbox').first().check()
    await expect(page.locator('.bulk-bar')).toBeVisible()
    const switchLibrary = async (name: string) => {
      await page
        .getByRole('banner')
        .getByRole('button', { name: /Library$/ })
        .click()
      await page.getByRole('dialog').getByRole('option', { name, exact: true }).click()
      await expect(page.getByRole('dialog')).toHaveCount(0)
      await expect(
        page.getByRole('banner').getByRole('button', { name: new RegExp(`${name}$`) }),
      ).toBeVisible()
    }
    const pinnedClock = new URL(page.url()).searchParams.get('snapshotAt')
    await switchLibrary('Other Library')
    await expect(page.locator('.bulk-bar')).toHaveCount(0)
    expect(new URL(page.url()).searchParams.get('snapshotAt')).toBe(pinnedClock)
    await expect(table.locator('tbody').getByRole('checkbox').first()).not.toBeChecked()
    // Remove the duration pin and install an old clock without changing scope.
    const cleanUrl = new URL(page.url())
    cleanUrl.searchParams.delete('filters')
    cleanUrl.searchParams.set('snapshotAt', '2020-01-01T00:00:00Z')
    await loadDocumentGrid(page, cleanUrl.toString(), (path) => page.goto(path))
    await expect(table).toBeVisible()
    const requestStart = requests.length
    await switchLibrary('Default Library')
    await expect(page).toHaveURL(/snapshotAt=2026-10-01/)
    await expect
      .poll(() =>
        requests
          .slice(requestStart)
          .some(
            (url) =>
              url.pathname.includes('/library-demo-1/') && !url.searchParams.has('snapshotAt'),
          ),
      )
      .toBe(true)
    expect(
      requests
        .slice(requestStart)
        .some(
          (url) =>
            url.pathname.includes('/library-demo-1/') &&
            url.searchParams.get('snapshotAt')?.startsWith('2020'),
        ),
    ).toBe(false)
    await testInfo.attach('layout-geometry', {
      body: JSON.stringify(
        await page.evaluate(() => ({
          width: innerWidth,
          height: innerHeight,
          bodyHeight: document.body.scrollHeight,
          rootHeight: document.documentElement.scrollHeight,
          pageHeight: document.querySelector('.page-content')?.clientHeight,
          pageScroll: document.querySelector('.page-content')?.scrollHeight,
        })),
      ),
      contentType: 'application/json',
    })
    await page.screenshot({
      path: testInfo.outputPath(`documents-${viewport}.png`),
      fullPage: false,
    })
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await issues.assertClean()
  })
}

const largeList = Array.from({ length: 1158 }, (_, index) => ({
  ...items[0]!,
  id: `row-${index}`,
  fileName: `Document ${index}.txt`,
}))

for (const theme of ['light', 'dark'] as const) {
  for (const width of [1280, 320]) {
    test(`columns keep visibility, order and pinning across reload in ${theme} at ${width}px`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      await page.setViewportSize({ width, height: 844 })
      await page.addInitScript((value) => {
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
      }, theme)
      await loadDocumentGrid(page, '/documents?pageSize=25', (path) =>
        openMockedApp(page, path, {
          authenticated: true,
          telemetryConsent: 'denied',
          documents: { ...documents, items: largeList },
        }),
      )
      const table = page.getByRole('table')
      await expect(table).toBeVisible()

      const columnsButton = page.getByRole('button', { name: 'Columns', exact: true })
      await columnsButton.press('Enter')
      const columnsMenu = page.getByRole('dialog', { name: 'Columns' })
      const cost = columnsMenu.getByRole('checkbox', { name: 'Show Cost column' })
      await expect(cost).toBeChecked()
      await cost.click()
      await expect(cost).not.toBeChecked()
      const sizeWidth = columnsMenu.getByRole('spinbutton', { name: 'Width of Size column' })
      await sizeWidth.fill('126')
      await sizeWidth.press('ArrowUp')
      await expect(sizeWidth).toBeFocused()
      await page.keyboard.press('ArrowUp')
      await expect(sizeWidth).toHaveValue('128')
      await columnsMenu.getByRole('button', { name: 'Move Type column earlier' }).click()
      await expect(
        columnsMenu.getByRole('button', { name: 'Move Type column later' }),
      ).toBeFocused()
      await columnsMenu.getByRole('button', { name: 'Pin Size column' }).click()
      await expect(
        columnsMenu.getByRole('button', { name: 'Move Size column later' }),
      ).toBeDisabled()
      await page.screenshot({ path: testInfo.outputPath('columns.png') })
      await page.keyboard.press('Escape')
      await expect(columnsButton).toBeFocused()
      const headers = table.locator('thead th:not(.pui-data-table__selection)')
      await expect(headers.first()).toHaveAccessibleName(/Size/)
      await expect(headers.nth(1)).toHaveAccessibleName(/Type/)
      const order = await headers.allTextContents()
      await loadDocumentGrid(page, page.url(), () => page.reload())
      await expect(table.locator('tbody tr')).toHaveCount(25)
      expect(await headers.allTextContents()).toEqual(order)
      await expect(table.getByRole('columnheader', { name: /Cost/ })).toHaveCount(0)
      const cell = table.locator('tbody tr').first().locator('td[data-pinned]')
      const region = page.locator('.pui-data-table__region')
      const left = await region.evaluate((el) => el.getBoundingClientRect().left + el.clientLeft)
      await region.evaluate((el) => {
        el.scrollLeft = el.scrollWidth
      })
      await expect.poll(() => region.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0)
      for (const pinned of [headers.first(), cell]) {
        await expect(pinned).toHaveAttribute('data-pinned', 'true')
        await expect
          .poll(() => pinned.evaluate((el) => Math.round(el.getBoundingClientRect().width)))
          .toBe(128)
        expect(await pinned.evaluate((el) => el.getBoundingClientRect().left)).toBeCloseTo(left, 0)
      }
      await page.screenshot({ path: testInfo.outputPath('pinned.png') })
      const pager = page.locator('.data-grid__pagination')
      const next = pager.getByRole('button', { name: 'Next', exact: true })
      await expect(next).toBeEnabled()
      await next.click()
      await expect(pager.getByRole('button', { name: 'Page 2', exact: true })).toHaveAttribute(
        'aria-current',
        'page',
      )
      await region.evaluate((el) => {
        el.scrollTop = 64
      })
      await expect.poll(() => region.evaluate((el) => el.scrollTop)).toBe(64)
      const typeFilter = table.getByRole('button', { name: /^Values in Type/ })
      await typeFilter.focus()
      await expect
        .poll(() => typeFilter.evaluate((el) => el.getBoundingClientRect().left))
        .toBeGreaterThanOrEqual(left + 128)
      await typeFilter.press('Enter')
      const filter = page.getByRole('dialog', { name: 'Type', exact: true })
      await filter.getByRole('checkbox', { name: /^application\/pdf/ }).click()
      await page.keyboard.press('Escape')
      await page.getByRole('button', { name: 'Clear column: Type' }).click()
      const name = table.getByRole('columnheader', { name: /^Name/ })
      await name.getByRole('button', { name: /Sort ascending/ }).click()
      await expect(name).toHaveAttribute('aria-sort', 'ascending')
      const search = page.getByRole('searchbox', { name: 'Search documents' })
      await search.fill('Document 1157.txt')
      await expect(table.locator('tbody tr')).toHaveCount(1)
      await table.getByRole('button', { name: /^Document 1157.txt/ }).click()
      await expect(page.getByRole('dialog', { name: 'Document inspector' })).toBeVisible()
      await page.keyboard.press('Escape')
      await columnsButton.click()
      await columnsMenu.getByRole('button', { name: 'Unpin Size column' }).click()
      await columnsMenu.getByRole('button', { name: 'Reset columns' }).click()
      await page.keyboard.press('Escape')
      await expect(headers.first()).toHaveAccessibleName(/Name/)
      await expect(table.getByRole('columnheader', { name: /Cost/ })).toBeVisible()
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      await issues.assertClean()
    })
  }
}
