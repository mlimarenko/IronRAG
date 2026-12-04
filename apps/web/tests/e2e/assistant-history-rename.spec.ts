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

for (const width of [1280, 390] as const) {
  test(`Escape cancels an inline rename before closing History at ${width}px`, async ({ page }) => {
    const issues = watchBrowserIssues(page)
    await page.setViewportSize({ width, height: width === 390 ? 844 : 900 })
    await page.addInitScript(() => {
      localStorage.setItem('ironrag.v1.locale', 'en')
    })
    await openMockedApp(page, '/assistant', {
      authenticated: true,
      telemetryConsent: 'denied',
      querySessions: [session],
    })

    const history = page.getByRole('button', { name: 'History', exact: true })
    await history.click()
    const drawer = page.getByRole('dialog', { name: 'History', exact: true })
    await expect(drawer).toBeVisible()

    const rename = drawer.getByRole('button', { name: 'Rename', exact: true })
    await rename.click()
    const input = drawer.getByRole('textbox', { name: 'Rename', exact: true })
    await expect(input).toBeFocused()

    await page.keyboard.press('Escape')

    await expect(drawer).toBeVisible()
    await expect(input).toBeHidden()
    await expect(rename).toBeFocused()

    await page.keyboard.press('Escape')

    await expect(drawer).toBeHidden()
    await expect(history).toBeFocused()
    await issues.assertClean()
  })
}
