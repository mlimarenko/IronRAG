import { expect, test, type Locator, type Page } from '@playwright/test'

import type { DocumentsMockConfig } from '../../src/shared/api/mocks/e2e'
import type { ContentDocumentListItem } from '../../src/shared/api/generated'
import documentGridItems from '../../src/shared/api/mocks/fixtures/document-grid'
import { loadDocumentGrid, openMockedApp } from './mock-app'

const items = documentGridItems()

// A long name without break opportunities is the mobile-width case for this
// queue: the row must stay inside the panel instead of widening the document.
const uploadName =
  'quarterly_report_2026_final_version_for_upload_queue_mobile_layout_regression_check.txt'

const failureGuidance = 'Upload a supported document format or convert the file before uploading.'

function documentsWith(rows: ContentDocumentListItem[]): DocumentsMockConfig {
  return {
    items: rows,
    document: { id: items[0]!.id, fileName: items[0]!.fileName, body: 'upload queue fixture' },
    revisions: [],
    upload: {
      delayMs: 2_000,
      failure: {
        status: 422,
        body: {
          title: 'Unsupported upload type',
          status: 422,
          code: 'unsupported_upload_type',
          detail: 'The uploaded file type has no parser.',
        },
      },
    },
  }
}

const scenarios: Array<{
  name: string
  rows: ContentDocumentListItem[]
  emptyLibrary: boolean
}> = [
  // The first file of an empty library: the queue region must already exist
  // while the empty state is the only content, and must not turn it into a grid.
  { name: 'empty library first upload', rows: [], emptyLibrary: true },
  { name: 'upload beside an existing document', rows: [items[0]!], emptyLibrary: false },
]

for (const scenario of scenarios) {
  for (const { width, theme } of [
    { width: 1440, theme: 'light' },
    { width: 390, theme: 'dark' },
  ]) {
    test(`${scenario.name} is announced in the persistent queue at ${width}px in ${theme}`, async ({
      page,
    }, testInfo) => {
      await page.setViewportSize({ width, height: 844 })
      await page.addInitScript((theme) => {
        localStorage.setItem('ironrag.v1.locale', 'en')
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      }, theme)
      const pageErrors: string[] = []
      page.on('pageerror', (error) => pageErrors.push(error.message))

      await loadDocumentGrid(page, '/documents', (path) =>
        openMockedApp(page, path, {
          authenticated: true,
          telemetryConsent: 'denied',
          documents: documentsWith(scenario.rows),
        }),
      )
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)

      if (scenario.emptyLibrary) {
        await expect(page.getByText('No documents yet')).toBeVisible()
      }

      // The region exists before the first upload, so its additions are announced.
      const queue = page.locator('.upload-file-list')
      await expect(queue).toHaveCount(1)
      expect(await queue.getAttribute('role')).toBe('status')
      expect(await queue.getAttribute('aria-live')).toBe('polite')
      expect(await queue.getAttribute('aria-atomic')).toBe('false')
      // An empty queue must not reserve space between the header and the content.
      expect(await queue.evaluate((element) => element.getBoundingClientRect().height)).toBe(0)
      expect(await queue.evaluate((element) => getComputedStyle(element).marginTop)).toBe('0px')

      await chooseFile(page, async (dialog) => {
        const hint = dialog.getByRole('textbox').first()
        await expect(hint).toHaveAccessibleName(/hint/i)
        await expect(hint).toHaveAccessibleDescription(/\S/)
        await hint.focus()
        await page.keyboard.press('Tab')
        await expect(dialog.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused()
        await page.keyboard.press('Tab')
        await expect(dialog.getByRole('button', { name: 'Upload', exact: true })).toBeFocused()
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await page.screenshot({ path: testInfo.outputPath(`upload-dialog-${theme}-${width}.png`) })
      })

      // The row is the queue's only announcement and the only failure message.
      const row = queue.locator(':scope > div').filter({ hasText: uploadName })
      await expect(row).toHaveCount(1)
      await expect(row.getByText('Uploading', { exact: true })).toBeVisible()
      await page.screenshot({
        path: testInfo.outputPath(`upload-queue-${width}-pending.png`),
      })

      await expect(row.getByText('Failed', { exact: true })).toBeVisible({ timeout: 10_000 })
      await expect(row.getByText(failureGuidance, { exact: true })).toBeVisible()
      await expect(queue.locator(':scope > div')).toHaveCount(1)
      // No batch toast repeats the row that stays in the live region.
      await expect(page.locator('[data-sonner-toast]')).toHaveCount(0)
      await expect(page.getByText(failureGuidance, { exact: true })).toHaveCount(1)
      if (scenario.emptyLibrary) {
        await expect(page.getByText('No documents yet')).toBeVisible()
      }

      // Observed only: programmatic focus reaches the header action. Where focus
      // went when the upload dialog closed is not asserted.
      const addContent = page.getByRole('button', { name: 'Add content' })
      await addContent.focus()
      await expect(addContent).toBeFocused()

      // The full guidance stays inside its row: no clipped or ellipsized text.
      const guidance = row.getByText(failureGuidance, { exact: true })
      expect(
        await guidance.evaluate(
          (element) =>
            element.scrollWidth <= element.clientWidth + 1 &&
            element.scrollHeight <= element.clientHeight + 1,
        ),
      ).toBe(true)

      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      await page.screenshot({
        path: testInfo.outputPath(`upload-queue-${width}-failed.png`),
      })
      expect(pageErrors).toEqual([])
    })
  }
}

test('a duplicate upload waits for an explicit replacement choice', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'en'))
  const existingDocument = items[0]!
  const writes = recordContentPosts(page)
  await loadDocumentGrid(page, '/documents', (path) =>
    openMockedApp(page, path, {
      authenticated: true,
      telemetryConsent: 'denied',
      documents: {
        ...documentsWith([existingDocument]),
        upload: {
          failure: {
            status: 409,
            body: {
              status: 409,
              code: 'duplicate_content',
              existingDocumentId: existingDocument.id,
            },
          },
        },
      },
    }),
  )

  await chooseFile(page)
  const conflict = page.getByRole('dialog', { name: 'File already exists' })
  await expect(conflict.getByRole('button', { name: 'Replace', exact: true })).toBeVisible()
  await expect(page.locator('.upload-file-list > div')).toHaveCount(0)
  await page.keyboard.press('Escape')
  await expect(conflict).toBeHidden()
  expect(writes).toHaveLength(1)
  expect(writes[0]).toMatch(/^\/v1\/content\/libraries\/[^/]+\/documents$/)
})

for (const { status, code, guidance } of [
  {
    status: 401,
    code: 'unauthorized',
    guidance:
      'Sign in if your session has expired. Otherwise, ask a workspace administrator to check your access to this library.',
  },
  {
    status: 403,
    code: 'forbidden',
    guidance: 'Ask a workspace administrator to check your access to this library.',
  },
]) {
  test(`upload denial ${status} explains access without suggesting another upload`, async ({
    page,
  }, testInfo) => {
    await page.setViewportSize({ width: 390, height: 844 })
    await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'en'))
    const writes = recordContentPosts(page)
    await loadDocumentGrid(page, '/documents', (path) =>
      openMockedApp(page, path, {
        authenticated: true,
        telemetryConsent: 'denied',
        documents: {
          ...documentsWith([]),
          upload: {
            failure: {
              status,
              body: { status, code },
            },
          },
        },
      }),
    )

    if (status === 401) {
      const [session] = await Promise.all([
        page.waitForResponse(
          (response) =>
            new URL(response.url()).pathname === '/v1/iam/context' &&
            response.request().method() === 'GET',
          { timeout: 6_000 },
        ),
        chooseFile(page),
      ])
      expect(session.status()).toBe(200)
    } else {
      await chooseFile(page)
    }

    const row = page.getByRole('status').filter({ hasText: uploadName })
    await expect(row.getByText('Failed', { exact: true })).toBeVisible()
    await expect(row.getByText(guidance, { exact: true })).toBeVisible()
    await expect(row.getByText(/Retry the upload/)).toHaveCount(0)
    await expect(page.getByRole('dialog')).toHaveCount(0)
    expect(writes).toHaveLength(1)
    expect(writes[0]).toMatch(/^\/v1\/content\/libraries\/[^/]+\/documents$/)
    await page.screenshot({ path: testInfo.outputPath(`upload-denied-${status}-390.png`) })
  })
}

function recordContentPosts(page: Page) {
  const writes: string[] = []
  page.on('request', (request) => {
    const path = new URL(request.url()).pathname
    if (request.method() === 'POST' && path.startsWith('/v1/content/')) writes.push(path)
  })
  return writes
}

async function chooseFile(page: Page, inspect?: (dialog: Locator) => Promise<void>) {
  await page
    .locator('input[type="file"]')
    .first()
    .setInputFiles({
      name: uploadName,
      mimeType: 'text/plain',
      buffer: Buffer.from('synthetic upload body'),
    })

  const dialog = page.getByRole('dialog', { name: 'Upload documents' })
  await expect(dialog).toBeVisible()
  await inspect?.(dialog)
  const confirm = dialog.getByRole('button', { name: 'Upload', exact: true })
  await confirm.focus()
  await expect(confirm).toBeFocused()
  await page.keyboard.press('Enter')
}
