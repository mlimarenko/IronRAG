import { expect, test, type Response } from '@playwright/test'

import { openMockedApp, watchBrowserIssues } from './mock-app'

const preferences = (method: 'GET' | 'PUT') => (response: Response) =>
  new URL(response.url()).pathname === '/v1/iam/preferences' &&
  response.request().method() === method

for (const width of [1440, 390]) {
  test(`account telemetry choice is remembered in the user menu at ${width}px`, async ({
    page,
  }) => {
    const issues = watchBrowserIssues(page)
    await page.setViewportSize({ width, height: width === 390 ? 844 : 1000 })
    await page.addInitScript(() => localStorage.clear())
    // The signed-in menu is actionable only after the account preference is
    // resolved; the choice itself must be acknowledged by the server.
    const accountLoaded = page.waitForResponse(preferences('GET'))
    await openMockedApp(page, '/dashboard', {
      authenticated: true,
      telemetryConsent: 'denied',
    })
    await accountLoaded

    await expect(page.getByTestId('analytics-consent')).toHaveCount(0)

    await page.getByRole('button', { name: 'User menu' }).click()
    const enable = page.getByRole('menuitem', { name: 'Turn on product analytics' })
    await expect(enable).toBeVisible()
    const persisted = page.waitForResponse(preferences('PUT'))
    await enable.click()
    expect((await persisted).status()).toBe(200)

    await page.getByRole('button', { name: 'User menu' }).click()
    const disable = page.getByRole('menuitem', { name: 'Turn off product analytics' })
    await expect(disable).toBeVisible()

    await issues.assertClean()
    // The acknowledgement, not a browser-local grant, keeps the menu settled.
    await expect(disable).toBeVisible()
  })
}

test('keeps the page and both consent decisions usable at 320px with 200% text', async ({
  page,
}, testInfo) => {
  // A signed-in account that has not chosen yet: the notice is expected, and
  // the choice itself is never changed here.
  await page.setViewportSize({ width: 320, height: 840 })
  await page.addInitScript(() => {
    localStorage.clear()
    localStorage.setItem('ironrag.v1.locale', 'ru')
    localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
  })
  await openMockedApp(page, '/dashboard', { authenticated: true, telemetryConsent: null })
  await page.addStyleTag({ content: 'html { font-size: 200% !important; }' })

  const banner = page.getByTestId('analytics-consent')
  await expect(banner).toBeVisible()
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  const actions = banner.locator('[data-slot="action-group"]')
  await expect(actions).toHaveAttribute('data-align', 'end')
  const decline = actions.getByRole('button', { name: 'Отклонить' })
  const allow = actions.getByRole('button', { name: 'Разрешить' })
  await expect(decline).toBeInViewport({ ratio: 1 })
  await expect(allow).toBeInViewport({ ratio: 1 })

  const description = banner.locator('.consent-banner__body')
  const scroll = await description.evaluate((node) => ({
    overflowY: getComputedStyle(node).overflowY,
    scrollHeight: node.scrollHeight,
    clientHeight: node.clientHeight,
  }))
  expect(scroll.overflowY).toBe('auto')
  expect(scroll.scrollHeight).toBeGreaterThan(scroll.clientHeight)

  const headerAction = page
    .locator('[data-slot="page-header"] [data-slot="action-group"]')
    .getByRole('button')
    .first()
  await headerAction.scrollIntoViewIfNeeded()
  await expect(headerAction).toBeInViewport({ ratio: 1 })

  await decline.focus()
  await expect(decline).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(allow).toBeFocused()
  await page.screenshot({ path: testInfo.outputPath('consent-320-200-dark.png') })

  await page.setViewportSize({ width: 320, height: 600 })
  await headerAction.focus()
  await expect(headerAction).toBeInViewport({ ratio: 1 })
  await expect(decline).toBeInViewport({ ratio: 1 })
  await expect(allow).toBeInViewport({ ratio: 1 })
  await description.focus()
  await page.keyboard.press('End')
  await expect.poll(() => description.evaluate((node) => node.scrollTop)).toBeGreaterThan(0)
  await page.keyboard.press('Tab')
  await expect(decline).toBeFocused()
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320)
  await page.screenshot({ path: testInfo.outputPath('consent-short.png') })
})

test('keeps the consent decisions in order on desktop', async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.addInitScript(() => {
    localStorage.clear()
    localStorage.setItem('ironrag.v1.locale', 'ru')
  })
  await openMockedApp(page, '/dashboard', { authenticated: true, telemetryConsent: null })

  const banner = page.getByTestId('analytics-consent')
  await expect(banner).toBeVisible()
  const actions = banner.locator('[data-slot="action-group"]')
  await expect(actions).toHaveAttribute('data-align', 'end')
  const decline = actions.getByRole('button', { name: 'Отклонить' })
  const allow = actions.getByRole('button', { name: 'Разрешить' })
  await expect(decline).toBeInViewport({ ratio: 1 })
  await expect(allow).toBeInViewport({ ratio: 1 })

  const [declineBox, allowBox] = await Promise.all([decline.boundingBox(), allow.boundingBox()])
  expect(declineBox).not.toBeNull()
  expect(allowBox).not.toBeNull()
  // One row, decision then grant, as before the shared ActionGroup.
  expect(Math.abs((declineBox?.y ?? 0) - (allowBox?.y ?? 0))).toBeLessThan(2)
  expect(declineBox?.x).toBeLessThan(allowBox?.x ?? 0)
  await page.screenshot({ path: testInfo.outputPath('consent-desktop.png') })
})
