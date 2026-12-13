import { expect, test } from '@playwright/test'

import { openMockedApp, watchBrowserIssues } from './mock-app'

const session = {
  conversationState: 'active',
  createdAt: '2026-01-01T00:00:00Z',
  id: 'session-rename',
  libraryId: 'library-demo-1',
  title: 'Reference conversation',
  turnCount: 1,
  updatedAt: '2026-01-01T00:00:00Z',
  workspaceId: 'workspace-alpha',
}

for (const width of [1280, 390, 320] as const) {
  test(`Escape cancels an inline rename before closing History at ${width}px`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: width === 390 ? 844 : 900 })
    const theme = width === 1280 ? 'light' : 'dark'
    await page.addInitScript((theme) => {
      localStorage.setItem('ironrag.v1.locale', 'en')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
    }, theme)
    await openMockedApp(page, '/assistant', {
      authenticated: true,
      telemetryConsent: 'denied',
      querySessions: [session],
    })

    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
    if (width === 320) await page.addStyleTag({ content: 'html { font-size: 200% !important; }' })
    const history = page.getByRole('button', { name: 'History', exact: true })
    await history.click()
    const drawer = page.getByRole('dialog', { name: 'History', exact: true })
    await expect(drawer).toBeVisible()

    const search = drawer.getByRole('searchbox', { name: 'Find a chat' })
    await search.fill('unrelated')
    await expect(drawer.getByText('No matching conversations')).toBeVisible()
    await search.clear()
    await expect(search).toBeFocused()
    const rename = drawer.getByRole('button', { name: 'Rename', exact: true })
    await rename.click()
    const input = drawer.getByRole('textbox', { name: 'Rename', exact: true })
    await expect(input).toBeFocused()
    const save = drawer.getByRole('button', { name: 'Save', exact: true })
    await expect(save).toBeDisabled()
    await input.fill('Revised title')
    await expect(save).toBeEnabled()
    await expect(save).toBeInViewport({ ratio: 1 })
    await page.screenshot({ path: testInfo.outputPath('rename.png') })
    await drawer.getByRole('button', { name: 'Cancel' }).click()
    await expect(rename).toBeFocused()
    await rename.click()
    await expect(input).toHaveValue(session.title)
    await page.keyboard.press('Escape')

    await expect(drawer).toBeVisible()
    await expect(input).toBeHidden()
    await expect(rename).toBeFocused()
    const remove = drawer.getByRole('button', { name: 'Delete', exact: true })
    await remove.click()
    const confirmation = page.getByRole('dialog', { name: 'Delete', exact: true })
    await expect(confirmation.getByRole('button', { name: 'Cancel' })).toBeFocused()
    await page.keyboard.press('Escape')
    await expect(remove).toBeFocused()

    await page.keyboard.press('Escape')

    await expect(drawer).toBeHidden()
    await expect(history).toBeFocused()
    await issues.assertClean()
  })
}
