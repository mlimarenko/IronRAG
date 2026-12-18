import { fileURLToPath } from 'node:url'
import path from 'node:path'

import { expect, test, type Download, type Page } from '@playwright/test'

import type { DocumentsMockConfig } from '../../src/shared/api/mocks/e2e'
import { openMockedApp, watchBrowserIssues } from './mock-app'

// Ordinary readers see only the current readable revision. Both download
// entry points must request its bytes; visibility is rechecked on every request.
const DOCUMENT_ID = 'doc-revision-e2e'
const REVISION_2_ID = 'rev-e2e-2'

const CURRENT_BODY = 'CURRENT READABLE REVISION -- revised handbook introduction\n'

const SOURCE_PATH = `/v1/content/documents/${DOCUMENT_ID}/source`

// The generated API client picks how to parse a response body from its
// Content-Type (`getParseAs` in `client/utils.gen.ts`): only `application/*`
// (among other binary families) resolves to `'blob'`; `text/*` resolves to
// `'text'` (a string). That once broke downloads of any document the backend
// serves as `text/*`, and it is fixed in `a891d89e` (IRG-78): `download()`
// passes an explicit `parseAs: 'blob'`, so the parse mode no longer depends
// on the response's Content-Type at all.
//
// This spec still mocks `application/octet-stream` on purpose: it is about
// revision selection (IRG-63), and a mime type that needs no override keeps
// the two concerns from being tested through one another. The `text/*` path
// has its own coverage in
// `apps/web/src/features/documents/components/documents-page/useDocumentInspectorController.test.ts`.
const SOURCE_MIME_TYPE = 'application/octet-stream'

const specDir = path.dirname(fileURLToPath(import.meta.url))
const screenshotDir = path.resolve(specDir, '..', '..', 'test-results', 'e2e')
const DESKTOP_SCREENSHOT_PATH = path.join(screenshotDir, 'documents-revision-download-desktop.png')
const MOBILE_SCREENSHOT_PATH = path.join(screenshotDir, 'documents-revision-download-375x812.png')

function documentsMockConfig(sourceUnavailable = false): DocumentsMockConfig {
  return {
    document: {
      id: DOCUMENT_ID,
      fileName: 'handbook.txt',
      fileType: 'txt',
      mimeType: SOURCE_MIME_TYPE,
      body: CURRENT_BODY,
    },
    revisions: [
      {
        id: REVISION_2_ID,
        revisionNumber: 2,
        body: CURRENT_BODY,
        mimeType: SOURCE_MIME_TYPE,
        createdAt: '2026-08-20T09:00:00.000Z',
      },
    ],
    ...(sourceUnavailable ? { unavailableRevisionId: REVISION_2_ID } : {}),
  }
}

async function readDownloadText(download: Download): Promise<string> {
  const stream = await download.createReadStream()
  if (!stream) return ''
  const chunks: Buffer[] = []
  for await (const chunk of stream) chunks.push(chunk as Buffer)
  return Buffer.concat(chunks).toString('utf8')
}

/**
 * Triggers `action` and waits for the browser's native download it causes,
 * returning the suggested filename and the actual saved bytes. This is the
 * most direct evidence of what the operator would end up with on disk.
 *
 * Earlier attempts at this spec used a `text/plain` mock Content-Type, under
 * which `page.waitForEvent('download')` never fired at all: the app's
 * `URL.createObjectURL` call threw on a string argument before ever reaching
 * `anchor.click()` — that failure mode looked like a Playwright or
 * gesture-detection limitation but was in fact downstream of the mock's mime
 * type. That defect is fixed (see the `SOURCE_MIME_TYPE` comment above); the
 * note stays because the symptom — a download event that simply never
 * arrives — reads as a harness problem and costs an hour every time.
 */
async function triggerDownload(page: Page, action: () => Promise<void>) {
  const [download] = await Promise.all([page.waitForEvent('download'), action()])
  return { filename: download.suggestedFilename(), text: await readDownloadText(download) }
}

/**
 * Records the `revisionId` query parameter of every outgoing source request,
 * in order, for later assertion. Deliberately non-blocking: gating a
 * download trigger on a `page.waitForRequest()` for one specific revisionId
 * would hang for the full test timeout if the code under test sends the
 * wrong (or no) revisionId — turning a content-mismatch bug into an opaque
 * "timeout exceeded" failure instead of a direct, diagnostic assertion.
 * `page.waitForResponse(...).text()` was also tried for this and reads an
 * empty body here: MSW serves these responses through a Service Worker, and
 * Playwright's CDP-based response-body capture does not reliably see bodies
 * a Service Worker synthesized rather than fetched over the network. Request
 * URLs don't have that problem, so this only inspects the request side.
 */
function recordSourceRequests(page: Page): (string | null)[] {
  const revisionIds: (string | null)[] = []
  page.on('request', (request) => {
    if (request.url().includes(SOURCE_PATH)) {
      revisionIds.push(new URL(request.url()).searchParams.get('revisionId'))
    }
  })
  return revisionIds
}

async function openRevisionsTab(page: Page, sourceUnavailable = false) {
  await openMockedApp(page, `/documents?documentId=${DOCUMENT_ID}`, {
    authenticated: true,
    documents: documentsMockConfig(sourceUnavailable),
  })
  await expect(page.getByRole('heading', { name: 'handbook.txt' })).toBeVisible()
  await page.getByRole('tab', { name: 'Revisions', exact: true }).click()
}

test('downloads only the current readable revision through both source entry points', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page)
  const sourceRequests = recordSourceRequests(page)
  await openRevisionsTab(page)

  const revision2Button = page.getByRole('button', { name: 'Download revision 2' })
  await expect(page.getByRole('button', { name: 'Download revision 1' })).toHaveCount(0)
  await expect(revision2Button).toBeVisible()

  const download2 = await triggerDownload(page, () => revision2Button.click())
  expect(download2.filename).toBe('handbook (v2).txt')
  expect(download2.text).toBe(CURRENT_BODY)
  expect(sourceRequests.at(-1)).toBe(REVISION_2_ID)

  // The document entry point omits the selector and resolves the same current revision.
  const currentDownload = await triggerDownload(page, () =>
    page.getByRole('button', { name: 'Download', exact: true }).click(),
  )
  expect(currentDownload.filename).toBe('handbook.txt')
  expect(currentDownload.text).toBe(CURRENT_BODY)
  expect(currentDownload.text).toBe(download2.text)
  expect(sourceRequests.at(-1)).toBeNull()

  const requestCount = sourceRequests.length
  const repeatedDownload = await triggerDownload(page, () => revision2Button.click())
  expect(repeatedDownload.text).toBe(CURRENT_BODY)
  expect(sourceRequests).toHaveLength(requestCount + 1)
  expect(sourceRequests.at(-1)).toBe(REVISION_2_ID)

  await issues.assertClean()
})

test('each revision row control is keyboard reachable and activatable with a distinguishable name', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page)
  const sourceRequests = recordSourceRequests(page)
  await openRevisionsTab(page)

  const revision2Button = page.getByRole('button', { name: 'Download revision 2' })
  await expect(revision2Button).toBeVisible()

  // Every row's control must carry its own accessible name, not a shared
  // generic one, so a screen-reader user can tell rows apart by name alone.
  const revisionButtons = page.getByRole('button', { name: /^Download revision \d+$/u })
  await expect(revisionButtons).toHaveCount(1)
  const names = await revisionButtons.evaluateAll((buttons) =>
    buttons.map((button) => button.getAttribute('aria-label')),
  )
  expect(new Set(names).size).toBe(names.length)

  await revision2Button.focus()
  await expect(revision2Button).toBeFocused()

  const download = await triggerDownload(page, () => page.keyboard.press('Enter'))
  expect(download.filename).toBe('handbook (v2).txt')
  expect(download.text).toBe(CURRENT_BODY)
  expect(sourceRequests.at(-1)).toBe(REVISION_2_ID)

  await issues.assertClean()
})

for (const theme of ['light', 'dark'] as const) {
  for (const width of [1440, 320]) {
    test(`shows the localized revision download error beside the revision and recovers on manual retry in ${theme} at ${width}px`, async ({
      page,
    }) => {
      // The mocked 404 is an intentional /v1/ error response, so this test does
      // not call `issues.assertClean()` — that helper treats every /v1/ >=400
      // response as a hard failure, which is exactly what this scenario needs
      // to trigger.
      await page.setViewportSize({ width, height: width === 320 ? 812 : 900 })
      await page.addInitScript((value) => {
        localStorage.setItem('ironrag.v1.locale', 'en')
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
      }, theme)
      await openRevisionsTab(page, true)
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)

      const revisionButton = page.getByRole('button', { name: 'Download revision 2' })
      const row = page.locator('.revision-list > div').filter({ has: revisionButton })
      await expect(revisionButton).toBeVisible()
      await revisionButton.click()

      const alert = row.locator('[role="alert"]')
      await expect(alert).toHaveText(
        'Could not download the file. Check access to the document, then try again.',
      )
      await expect(alert).not.toContainText('CANARY-RAW-BACKEND-DETAIL-DO-NOT-DISPLAY')
      expect(
        await alert.evaluate((element) => element.parentElement?.matches('.revision-list > div')),
      ).toBe(true)
      const alertId = await alert.getAttribute('id')
      expect(alertId).toBe(`revision-download-error-${REVISION_2_ID}`)
      await expect(revisionButton).toHaveAttribute('aria-describedby', alertId!)
      const [rowBox, alertBox] = await Promise.all([row.boundingBox(), alert.boundingBox()])
      expect(rowBox).not.toBeNull()
      expect(alertBox).not.toBeNull()
      expect(alertBox!.width).toBeGreaterThanOrEqual(rowBox!.width - 1)
      expect(alertBox!.x).toBeGreaterThanOrEqual(0)
      expect(alertBox!.x + alertBox!.width).toBeLessThanOrEqual(width + 1)
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
        width,
      )

      // Recover through the same manual action after repairing the mock fixture.
      await page.evaluate(() => {
        const documents = window.__IRONRAG_E2E_MOCKS__?.documents
        if (documents) delete documents.unavailableRevisionId
      })
      const download = await triggerDownload(page, () => revisionButton.click())
      expect(download.filename).toBe('handbook (v2).txt')
      expect(download.text).toBe(CURRENT_BODY)
      await expect(alert).toHaveCount(0)
      await expect(revisionButton).not.toHaveAttribute('aria-describedby', /.+/)
    })
  }
}

test('captures the revisions list at desktop and a constrained viewport', async ({ page }) => {
  const issues = watchBrowserIssues(page)
  await openRevisionsTab(page)
  const facts = page.locator('.inspector-facts')
  const type = facts.getByText(SOURCE_MIME_TYPE, { exact: true })
  const size = facts.getByText(`${CURRENT_BODY.length} B`, { exact: true })
  await expect(page.getByRole('button', { name: 'Download revision 1' })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Download revision 2' })).toBeVisible()
  await expect(type).toBeVisible()
  await expect(size).toBeVisible()

  await page.screenshot({ path: DESKTOP_SCREENSHOT_PATH })

  // Resize in place rather than reopening the inspector at 375px: below the
  // desktop breakpoint the document table is CSS-hidden in favor of
  // `.mobile-card-list`, which is a different entry point into the
  // inspector and not what this screenshot is verifying.
  await page.setViewportSize({ width: 375, height: 812 })
  await expect(page.getByRole('button', { name: 'Download revision 1' })).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Download revision 2' })).toBeVisible()
  await expect(type).toBeVisible()
  await expect(size).toBeVisible()
  expect(await facts.evaluate((element) => element.scrollWidth)).toBeLessThanOrEqual(
    await facts.evaluate((element) => element.clientWidth),
  )

  await page.screenshot({ path: MOBILE_SCREENSHOT_PATH })

  const more = page.getByLabel('More actions', { exact: true })
  await more.press('Enter')
  const remove = page.getByRole('dialog').getByRole('button', { name: 'Delete', exact: true })
  await expect(remove).toBeInViewport({ ratio: 1 })
  await more.press('Enter')
  await expect(remove).toBeHidden()

  await issues.assertClean()
})

test('keeps failure details out of the list and exposes replacement in the inspector', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  const config = documentsMockConfig()
  await openMockedApp(page, '/documents', {
    authenticated: true,
    documents: {
      ...config,
      document: {
        ...config.document,
        fileName: 'attachment-with-a-long-file-name-that-must-not-hide-the-status.jpg',
        status: 'failed',
        readiness: 'failed',
        failureCode: 'upload_extraction_failed',
      },
    },
  })

  const tab = page.getByRole('tab', { name: 'List', exact: true })
  await expect(page.getByRole('tablist', { name: 'Documents' })).toHaveCSS('box-shadow', 'none')
  await expect(page.getByRole('tabpanel', { name: 'List' })).toHaveCSS('border-left-width', '0px')
  await tab.focus()
  await page.keyboard.press('Tab')
  await page.keyboard.press('Shift+Tab')
  await expect(tab).toBeFocused()
  await expect(tab).toHaveCSS('outline-style', 'solid')

  const reason =
    'The file was accepted, but text or structured content could not be extracted from it.'
  const status = page.getByRole('button', { name: 'Failed: Details' })
  await expect(status).toBeVisible()
  await expect(page.getByText(reason, { exact: true })).toHaveCount(0)
  await status.click()
  const inspector = page.getByRole('dialog', { name: 'Document inspector' })
  await expect(inspector.getByText(reason, { exact: true })).toBeVisible()
  const replace = inspector.getByRole('button', { name: 'Replace File' })
  await expect(replace).toBeVisible()
  await expect(inspector.getByRole('button', { name: 'Retry Processing' })).toHaveCount(0)
  await page.screenshot({ path: testInfo.outputPath('failed-document-desktop.png') })

  await page.setViewportSize({ width: 320, height: 812 })
  await expect(replace).toBeInViewport()
  const badgeLabel = inspector.locator('.inspector-title .badge__label')
  await expect(badgeLabel).toHaveText('Failed')
  expect(await badgeLabel.evaluate((label) => label.scrollWidth <= label.clientWidth)).toBe(true)
  await page.screenshot({ path: testInfo.outputPath('failed-document-mobile.png') })
  await replace.click()
  const picker = page.getByRole('dialog', { name: 'Replace File', exact: true })
  await expect(picker).toBeVisible()
  const confirm = picker.getByRole('button', { name: 'Replace file', exact: true })
  await expect(confirm).toBeDisabled()
  await picker.locator('input[type=file]').setInputFiles({
    name: 'replacement.txt',
    mimeType: 'text/plain',
    buffer: Buffer.from('Replacement text'),
  })
  await expect(confirm).toBeEnabled()
  await picker.getByRole('button', { name: 'Cancel' }).click()
  await expect(picker).not.toBeVisible()
  await expect(replace).toBeFocused()

  await page.evaluate(() => localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark')))
  await page.reload()
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  await expect(replace).toBeInViewport()
  await page.addStyleTag({ content: 'html { font-size: 200%; }' })
  expect(await badgeLabel.evaluate((label) => label.scrollWidth <= label.clientWidth)).toBe(true)
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await page.screenshot({ path: testInfo.outputPath('failed-document-mobile-dark.png') })
  await issues.assertClean()
})
