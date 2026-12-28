import { expect, test } from '@playwright/test'

import type { DocumentsMockConfig } from '../../src/shared/api/mocks/e2e'
import documentGridItems from '../../src/shared/api/mocks/fixtures/document-grid'
import { loadDocumentGrid, openMockedApp, watchBrowserIssues } from './mock-app'

const items = documentGridItems()

function documentsConfig(): DocumentsMockConfig {
  return {
    items,
    document: {
      id: items[0]!.id,
      fileName: items[0]!.fileName,
      body: 'Original source text',
    },
    revisions: [
      {
        id: 'source-revision',
        revisionNumber: 1,
        body: 'Original source text',
        documentHint: 'Old hint',
      },
    ],
  }
}

for (const width of [1440, 320] as const) {
  test(`inspector neighbors preserve list context, tab, focus and Escape at ${width}px`, async ({
    page,
  }) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: width === 320 ? 700 : 900 })
    const filters = JSON.stringify({ status: ['string:failed', 'string:ready'] })
    const params = new URLSearchParams({
      filters,
      pageSize: '25',
      q: 'Row document',
      sort: 'file_name:asc',
    })
    const path = `/documents?${params}`
    await loadDocumentGrid(page, path, (target) =>
      openMockedApp(page, target, {
        authenticated: true,
        documents: documentsConfig(),
      }),
    )

    const initialUrl = new URL(page.url())
    const snapshotAt = initialUrl.searchParams.get('snapshotAt')
    expect(snapshotAt).toBeTruthy()
    expect(initialUrl.searchParams.get('q')).toBe('Row document')
    expect(initialUrl.searchParams.get('sort')).toBe('file_name:asc')
    expect(initialUrl.searchParams.get('pageSize')).toBe('25')
    expect(initialUrl.searchParams.get('filters')).toBe(filters)

    const row24 = page.getByRole('button', { name: /^Row document 24/ })
    await row24.click()
    const inspector = page.getByRole('dialog', { name: 'Document inspector' })
    await expect(inspector.getByRole('heading', { name: 'Row document 24.txt' })).toBeVisible()
    await inspector.getByRole('tab', { name: 'Revisions' }).click()
    await expect(inspector.getByRole('tab', { name: 'Revisions' })).toHaveAttribute(
      'aria-selected',
      'true',
    )

    await inspector.getByRole('button', { name: 'Next document', exact: true }).click()
    await expect(inspector.getByRole('heading', { name: 'Row document 25.txt' })).toBeVisible()
    await expect(inspector.getByRole('tab', { name: 'Revisions' })).toHaveAttribute(
      'aria-selected',
      'true',
    )
    await expect(inspector.locator('[data-inspector-nav="next"]')).toBeFocused()
    if (width === 1440) {
      await expect(page.getByRole('button', { name: /^Row document 25/ })).toBeVisible()
    }

    await inspector.getByRole('button', { name: 'Previous document', exact: true }).click()
    await expect(inspector.getByRole('heading', { name: 'Row document 24.txt' })).toBeVisible()
    await expect(inspector.getByRole('tab', { name: 'Revisions' })).toHaveAttribute(
      'aria-selected',
      'true',
    )
    await expect(inspector.locator('[data-inspector-nav="previous"]')).toBeFocused()

    const afterRoundTrip = new URL(page.url())
    expect(afterRoundTrip.searchParams.get('snapshotAt')).toBe(snapshotAt)
    expect(afterRoundTrip.searchParams.get('q')).toBe('Row document')
    expect(afterRoundTrip.searchParams.get('sort')).toBe('file_name:asc')
    expect(afterRoundTrip.searchParams.get('pageSize')).toBe('25')
    expect(afterRoundTrip.searchParams.get('filters')).toBe(filters)
    expect(afterRoundTrip.searchParams.get('documentId')).toBe(items[24]!.id)

    await page.keyboard.press('Escape')
    await expect(inspector).toBeHidden()
    await expect(row24).toBeFocused()
    const afterEscape = new URL(page.url())
    expect(afterEscape.searchParams.get('snapshotAt')).toBe(snapshotAt)
    expect(afterEscape.searchParams.get('q')).toBe('Row document')
    expect(afterEscape.searchParams.get('sort')).toBe('file_name:asc')
    expect(afterEscape.searchParams.get('pageSize')).toBe('25')
    expect(afterEscape.searchParams.get('filters')).toBe(filters)
    expect(afterEscape.searchParams.get('documentId')).toBeNull()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await issues.assertClean()
  })
}

test('choosing another row asks before discarding a dirty hint draft', async ({ page }) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await page.setViewportSize({ width: 1440, height: 900 })
  await loadDocumentGrid(page, '/documents?pageSize=25&sort=file_name%3Aasc', (target) =>
    openMockedApp(page, target, {
      authenticated: true,
      documents: documentsConfig(),
    }),
  )

  await page.getByRole('button', { name: /^Row document 00/ }).click()
  const inspector = page.getByRole('dialog', { name: 'Document inspector' })
  await expect(inspector.getByRole('heading', { name: 'Row document 00.txt' })).toBeVisible()
  await inspector.getByRole('button', { name: 'Edit hint' }).click()
  const hint = inspector.getByRole('textbox', { name: /Assistant hint/ })
  await expect(hint).toHaveValue('Old hint')
  await hint.fill('Unsaved draft')

  const row01 = page.getByRole('button', { name: /^Row document 01/ })
  await row01.click()
  let confirm = page.getByRole('dialog', { name: 'Unsaved changes' })
  await expect(confirm).toBeVisible()
  expect(new URL(page.url()).searchParams.get('documentId')).toBe(items[0]!.id)
  await confirm.getByRole('button', { name: 'Cancel', exact: true }).click()
  await expect(confirm).toBeHidden()
  await expect(inspector.getByRole('heading', { name: 'Row document 00.txt' })).toBeVisible()
  await expect(hint).toHaveValue('Unsaved draft')

  await row01.click()
  confirm = page.getByRole('dialog', { name: 'Unsaved changes' })
  await expect(confirm).toBeVisible()
  await confirm.getByRole('button', { name: 'Close without saving' }).click()
  await expect(confirm).toBeHidden()
  await expect(inspector.getByRole('heading', { name: 'Row document 01.txt' })).toBeVisible()
  await expect(inspector.getByRole('textbox', { name: /Assistant hint/ })).toHaveCount(0)
  expect(new URL(page.url()).searchParams.get('documentId')).toBe(items[1]!.id)
  await issues.assertClean()
})
