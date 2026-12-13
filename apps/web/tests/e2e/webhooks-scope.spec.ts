import { expect, test, type Page } from '@playwright/test'

import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { openMockedApp, watchBrowserIssues } from './mock-app'

const workspaceId = 'workspace-alpha'

const sharedLibraries = [
  catalogLibrary({ displayName: 'Shared', id: 'library-a', slug: 'library-a' }),
  catalogLibrary({ displayName: 'Shared', id: 'library-b', slug: 'library-b' }),
]

function subscription(id: string, displayName: string, libraryId: string) {
  return {
    active: true,
    deletionPending: false,
    createdAt: '2026-08-01T00:00:00Z',
    displayName,
    eventTypes: ['revision.ready'],
    id,
    libraryId,
    targetUrl: `https://example.test/${id}`,
    updatedAt: '2026-08-01T00:00:00Z',
    workspaceId,
  }
}

async function setView(page: Page, width: number, height: number, theme: string) {
  await page.setViewportSize({ width, height })
  await page.addInitScript(
    ({ theme }) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      localStorage.setItem('ironrag.v1.locale', 'en')
    },
    { theme },
  )
}

for (const width of [320, 1440]) {
  test.describe(`webhook scope identity at ${width}px`, () => {
    test.use({ hasTouch: width === 320, reducedMotion: 'reduce' })
    for (const theme of ['light', 'dark']) {
      test(`keeps two identically named libraries separate in ${theme}`, async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        await setView(page, width, width === 320 ? 640 : 900, theme)
        await openMockedApp(page, '/admin/webhooks', {
          authenticated: true,
          libraries: sharedLibraries,
          telemetryConsent: 'denied',
          webhooks: [
            subscription('hook-a', 'Hook A', 'library-a'),
            subscription('hook-b', 'Hook B', 'library-b'),
          ],
        })
        const grid = page.getByRole('table', { name: 'Webhooks' })
        await expect(grid.getByText('Hook A', { exact: true })).toBeVisible()
        await expect(grid.getByText('Hook B', { exact: true })).toBeVisible()
        await expect(page.locator('html')).toHaveAttribute('data-theme', theme)

        await expect(grid.getByText('Shared · library-a', { exact: true })).toBeVisible()
        await expect(grid.getByText('Shared · library-b', { exact: true })).toBeVisible()
        await expect(grid.getByText('Shared', { exact: true })).toHaveCount(0)

        const filter = grid.getByRole('columnheader', { name: 'Scope' }).getByRole('button', {
          name: /Values in Scope/,
        })
        await filter.click()
        const menu = page.getByRole('dialog', { name: 'Scope' })
        await expect(menu.getByRole('checkbox', { name: /^Shared · / })).toHaveCount(2)
        await menu.getByRole('checkbox', { name: /^Shared · library-b/ }).click()
        await page.keyboard.press('Escape')
        await expect(filter).toBeFocused()

        await expect(grid.getByText('Hook B', { exact: true })).toBeVisible()
        await expect(grid.getByText('Hook A', { exact: true })).toHaveCount(0)
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await page.screenshot({
          path: testInfo.outputPath(`webhook-scope-${width}-${theme}.png`),
        })
        await testInfo.attach('scope filter', {
          body: JSON.stringify({ width, theme, options: 2, kept: 'Hook B' }),
          contentType: 'application/json',
        })
        await issues.assertClean()
      })
    }
  })
}
