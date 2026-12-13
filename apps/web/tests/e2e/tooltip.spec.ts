import { expect, test } from '@playwright/test'

import { openMockedApp, watchBrowserIssues } from './mock-app'

test.describe('shared command hints', () => {
  test.use({ hasTouch: true })

  for (const [theme, width] of [
    ['light', 1440],
    ['dark', 1440],
    ['light', 320],
    ['dark', 320],
  ] as const) {
    test(`opens one custom hint from focus and closes it on Escape in ${theme} at ${width}px`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      await page.setViewportSize({ width, height: 844 })
      await page.addInitScript((value) => {
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
      }, theme)
      await openMockedApp(page, '/dashboard', { authenticated: true })

      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      const trigger = page.getByRole('button', { name: 'Search or jump to…' })
      await trigger.focus()
      expect(await trigger.getAttribute('title')).toBeNull()

      const hint = page.getByRole('tooltip')
      await expect(hint).toHaveText('Search or jump to…')
      const hintStyle = await hint.evaluate((element) => {
        const style = getComputedStyle(element)
        return { background: style.backgroundColor, color: style.color }
      })
      expect(hintStyle.background).not.toBe('rgba(0, 0, 0, 0)')
      expect(hintStyle.color).not.toBe(hintStyle.background)

      const box = await hint.boundingBox()
      expect(box).not.toBeNull()
      expect(box!.x).toBeGreaterThanOrEqual(0)
      expect(box!.x + box!.width).toBeLessThanOrEqual(width)

      // The content stays readable while the pointer crosses from the trigger
      // onto the hint itself.
      await hint.hover()
      await page.waitForTimeout(400)
      await expect(hint).toBeVisible()

      await page.screenshot({
        path: testInfo.outputPath(`command-hint-${theme}-${width}.png`),
        fullPage: true,
      })

      await page.keyboard.press('Escape')
      await expect(hint).toHaveCount(0)
      await expect(trigger).toBeFocused()
      await issues.assertClean()
    })
  }

  test('keeps the keyboard hint when Tab scrolls a command into view', async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width: 320, height: 420 })
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'ru'))
    await openMockedApp(page, '/dashboard', { authenticated: true, telemetryConsent: 'denied' })
    await page.addStyleTag({ content: 'html { font-size: 200% }' })
    const graph = page.getByRole('button', { name: /^К графу/ })
    await page.getByRole('button', { name: /^К ответам/ }).focus()
    await expect(graph).not.toBeInViewport({ ratio: 1 })
    await page.keyboard.press('Tab')
    await expect(graph).toBeFocused()
    await expect(graph).toBeInViewport({ ratio: 1 })
    await issues.assertClean()
    const hint = page.getByRole('tooltip')
    await expect(hint).toContainText('Граф связывает факты')
    await expect(hint).toBeInViewport({ ratio: 1 })
    await page.screenshot({ path: testInfo.outputPath('hint-after-scroll.png') })
    await page.keyboard.press('Escape')
    await expect(hint).toHaveCount(0)
    await expect(graph).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(page.getByRole('dialog').getByRole('link').first()).toBeFocused()
  })

  test('runs the command on the first touch instead of only showing a hint', async ({ page }) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width: 320, height: 844 })
    await openMockedApp(page, '/dashboard', { authenticated: true })

    await page.getByRole('button', { name: 'Search or jump to…' }).tap()
    const palette = page.getByRole('dialog', { name: 'Search', exact: true })
    await expect(palette).toBeVisible()
    await page.keyboard.press('Escape')
    await expect(palette).toHaveCount(0)
    await issues.assertClean()
  })
})
