import { expect, test, type Page } from '@playwright/test'

import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { chooseOption, openMockedApp, watchBrowserIssues } from './mock-app'

const workspaceId = 'workspace-alpha'

const shellLibrary = catalogLibrary({
  id: 'library-shell',
  displayName: 'Shell Library',
  slug: 'shell-library',
  workspaceId,
})

const sharedLibraries = [
  catalogLibrary({ displayName: 'Shared', id: 'library-a', slug: 'shared-a', workspaceId }),
  catalogLibrary({ displayName: 'Shared', id: 'library-b', slug: 'shared-b', workspaceId }),
]

const fillers = Array.from({ length: 100 }, (_, index) =>
  catalogLibrary({
    displayName: `Filler ${index}`,
    id: `library-${index}`,
    slug: `filler-${index}`,
    workspaceId,
  }),
)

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

function recordCatalogPages(page: Page) {
  const offsets: number[] = []
  page.on('request', (request) => {
    const url = new URL(request.url())
    if (
      url.pathname === `/v1/catalog/workspaces/${workspaceId}/libraries` &&
      url.searchParams.get('limit') === '100'
    ) {
      offsets.push(Number(url.searchParams.get('offset') ?? 0))
    }
  })
  return offsets
}

for (const theme of ['light', 'dark']) {
  test(`narrow token picker waits for every page in ${theme}`, async ({ page }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await setView(page, 320, 640, theme)
    await openMockedApp(page, '/admin/access', {
      authenticated: true,
      catalogLibraries: [...fillers.slice(0, 99), sharedLibraries[0]!, sharedLibraries[1]!],
      catalogPageDelayMs: 1500,
      catalogWorkspaces: [{ id: workspaceId, name: 'Default Workspace', slug: 'default' }],
      telemetryConsent: 'denied',
      tokens: [],
    })
    await page.getByRole('button', { name: 'Create token' }).click()
    const dialog = page.getByRole('dialog', { name: 'Create token' })
    await dialog.getByRole('textbox', { name: 'Label' }).fill('Shared reader')
    await dialog.getByRole('checkbox', { name: 'Library read + export' }).click()
    await chooseOption(dialog.getByRole('combobox', { name: 'Scope' }), 'Library')

    await expect(dialog.getByRole('group', { name: 'Libraries' })).toHaveCount(0)
    await expect(dialog.getByRole('button', { name: 'Create token' })).toBeDisabled()
    const second = dialog.getByRole('checkbox', { name: 'Shared · shared-b' })
    await expect(second).toBeVisible()
    await expect(dialog.getByRole('checkbox', { name: 'Shared · shared-a' })).toBeVisible()
    await second.click()
    await expect(second).toBeChecked()
    await expect(dialog.getByRole('button', { name: 'Create token' })).toBeEnabled()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320)
    await page.screenshot({
      path: testInfo.outputPath(`token-picker-pending-320-${theme}.png`),
    })
    await issues.assertClean()
  })
}

for (const width of [320, 1440]) {
  test.describe(`library picker scopes at ${width}px`, () => {
    test.use({ hasTouch: width === 320, reducedMotion: 'reduce' })
    for (const theme of ['light', 'dark']) {
      test(`reads a catalog page after the first in ${theme}`, async ({ page }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        const offsets = recordCatalogPages(page)
        const target = catalogLibrary({
          displayName: 'Far Library',
          id: 'library-far',
          slug: 'far-library',
          workspaceId,
        })
        await setView(page, width, width === 320 ? 640 : 900, theme)
        await openMockedApp(page, '/admin/webhooks', {
          authenticated: true,
          catalogLibraries: [...fillers, target],
          libraries: [shellLibrary],
          telemetryConsent: 'denied',
          webhooks: [subscription('hook-far', 'Far hook', target.id)],
        })
        const grid = page.getByRole('table', { name: 'Webhooks' })
        await expect(grid.getByText('Far Library', { exact: true })).toBeVisible()
        await expect.poll(() => offsets).toEqual([0, 100])

        const filter = grid.getByRole('columnheader', { name: 'Scope' }).getByRole('button', {
          name: /Values in Scope/,
        })
        await filter.click()
        const menu = page.getByRole('dialog', { name: 'Scope' })
        await expect(menu.getByRole('checkbox', { name: /^Far Library/ })).toBeVisible()
        await page.keyboard.press('Escape')
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await page.screenshot({
          path: testInfo.outputPath(`far-library-${width}-${theme}.png`),
        })
        await issues.assertClean()
      })

      test(`keeps an unavailable library distinguishable by id in ${theme}`, async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        await setView(page, width, width === 320 ? 640 : 900, theme)
        await openMockedApp(page, '/admin/webhooks', {
          authenticated: true,
          catalogLibraries: [shellLibrary],
          libraries: [shellLibrary],
          telemetryConsent: 'denied',
          webhooks: [subscription('hook-ghost', 'Ghost hook', 'library-ghost')],
        })
        const grid = page.getByRole('table', { name: 'Webhooks' })
        await expect(grid.getByText('Library · library-ghost', { exact: true })).toBeVisible()

        const filter = grid.getByRole('columnheader', { name: 'Scope' }).getByRole('button', {
          name: /Values in Scope/,
        })
        await filter.click()
        const menu = page.getByRole('dialog', { name: 'Scope' })
        await expect(menu.getByRole('checkbox', { name: /^Library · library-ghost/ })).toBeVisible()
        await page.keyboard.press('Escape')
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await page.screenshot({
          path: testInfo.outputPath(`ghost-library-${width}-${theme}.png`),
        })
        await issues.assertClean()
      })

      test(`selects the chosen duplicate webhook library in ${theme}`, async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        await setView(page, width, width === 320 ? 640 : 900, theme)
        await openMockedApp(page, '/admin/webhooks', {
          authenticated: true,
          libraries: sharedLibraries,
          telemetryConsent: 'denied',
          webhooks: [],
        })
        await page.getByRole('button', { name: 'Create webhook' }).click()
        const dialog = page.getByRole('dialog', { name: 'Create webhook' })
        await chooseOption(dialog.getByRole('combobox', { name: 'Scope' }), 'Library')
        const library = dialog.getByRole('combobox', { name: 'Library' })
        await chooseOption(library, 'Shared · shared-b')
        await expect(library).toHaveText('Shared · shared-b')
        await page.screenshot({
          path: testInfo.outputPath(`webhook-picker-${width}-${theme}.png`),
        })
        await issues.assertClean()
      })

      test(`selects the chosen duplicate token library in ${theme}`, async ({ page }, testInfo) => {
        const issues = watchBrowserIssues(page, { readOnly: true })
        await setView(page, width, width === 320 ? 640 : 900, theme)
        await openMockedApp(page, '/admin/access', {
          authenticated: true,
          catalogLibraries: sharedLibraries,
          catalogWorkspaces: [{ id: workspaceId, name: 'Default Workspace', slug: 'default' }],
          libraries: sharedLibraries,
          telemetryConsent: 'denied',
          tokens: [],
        })
        await page.getByRole('button', { name: 'Create token' }).click()
        const dialog = page.getByRole('dialog', { name: 'Create token' })
        await dialog.getByRole('textbox', { name: 'Label' }).fill('Shared reader')
        await dialog.getByRole('checkbox', { name: 'Library read + export' }).click()
        await chooseOption(dialog.getByRole('combobox', { name: 'Scope' }), 'Library')
        const second = dialog.getByRole('checkbox', { name: 'Shared · shared-b' })
        await second.click()
        await expect(second).toBeChecked()
        await expect(dialog.getByRole('button', { name: 'Create token' })).toBeEnabled()
        await page.screenshot({
          path: testInfo.outputPath(`token-picker-${width}-${theme}.png`),
        })
        await issues.assertClean()
      })
    }
  })
}
