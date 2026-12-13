import { expect, test, type Locator } from '@playwright/test'
import iamTokens from '../../src/shared/api/mocks/fixtures/iam-tokens'
import { contrast, failDeletes, openMockedApp, watchBrowserIssues } from './mock-app'

const tokens = iamTokens()

test('keeps focus and edits through a failed revoke, cancel and retry', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  await page.setViewportSize({ width: 320, height: 480 })
  const token = tokens[0]!
  await failDeletes(page, `/v1/iam/tokens/${token.principalId}`, [1])
  await openMockedApp(page, '/admin/access', {
    authenticated: true,
    telemetryConsent: 'denied',
    tokens: tokens.slice(0, 2),
  })
  const search = page.getByRole('searchbox')
  await search.fill(token.label)
  await page.getByRole('button', { name: token.label, exact: true }).press('Enter')
  const drawer = page.getByRole('dialog', { name: token.label, exact: true })
  const label = drawer.getByRole('textbox', { name: 'Label' })
  await label.fill('Local draft')
  const revoke = drawer.getByRole('button', { name: 'Revoke & delete' })
  await revoke.press('Enter')
  const confirm = page.getByRole('dialog', { name: 'Revoke and delete token' })
  const remove = confirm.getByRole('button', { name: 'Revoke & delete' })
  await page.evaluate(() => window.dispatchEvent(new Event('offline')))
  await remove.press('Enter')
  const alert = confirm.getByRole('alert')
  await expect(alert).toHaveText('Failed to delete token')
  await expect(remove).toBeFocused()
  await expect(page.locator('.drawer-content')).toHaveAttribute('aria-hidden', 'true')
  await expect(page.locator('.drawer-content button[type=submit]')).toBeDisabled()
  await expect(page.locator('.drawer-content input[type=date]')).toBeDisabled()
  const colors = await alert.evaluate(
    (node) =>
      [
        getComputedStyle(node).color,
        getComputedStyle(node.parentElement!).backgroundColor,
      ] as const,
  )
  expect(contrast(...colors)).toBeGreaterThanOrEqual(4.5)
  await page.screenshot({ path: testInfo.outputPath('revoke-failed.png') })
  await page.keyboard.press('Tab')
  await expect(confirm.getByRole('button', { name: 'Close', exact: true })).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(revoke).toBeFocused()
  await expect(label).toHaveValue('Local draft')
  await expect(drawer.getByRole('button', { name: 'Save' })).toBeEnabled()
  await page.evaluate(() => window.dispatchEvent(new Event('online')))
  await revoke.press('Enter')
  await expect(confirm.getByRole('button', { name: 'Cancel' })).toBeFocused()
  await expect(alert).toHaveCount(0)
  await remove.press('Enter')
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await expect(search).toHaveValue(token.label)
  await expect(search).toBeFocused()
  await expect(page.getByText('No matches', { exact: true })).toBeVisible()
  await issues.assertClean()
})

test('returns focus to the list action after revoking the last token', async ({ page }) => {
  const issues = watchBrowserIssues(page)
  const token = tokens[0]!
  await openMockedApp(page, '/admin/access', {
    authenticated: true,
    telemetryConsent: 'denied',
    tokens: [token],
  })
  const open = page.getByRole('button', { name: token.label, exact: true })
  await open.press('Enter')
  const drawer = page.getByRole('dialog', { name: token.label })
  await drawer.getByRole('button', { name: 'Revoke & delete' }).press('Enter')
  const confirm = page.getByRole('dialog', { name: 'Revoke and delete token' })
  await confirm.getByRole('button', { name: 'Revoke & delete' }).press('Enter')
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await expect(open).toHaveCount(0)
  await expect(page.getByText('No tokens yet')).toBeVisible()
  await expect(page.getByRole('button', { name: 'Create token' })).toBeFocused()
  await issues.assertClean()
})

async function expectInsideViewport(element: Locator, width: number) {
  const box = await element.boundingBox()
  expect(box).not.toBeNull()
  expect(box!.x).toBeGreaterThanOrEqual(0)
  expect(box!.x + box!.width).toBeLessThanOrEqual(width)
}

for (const theme of ['light', 'dark']) {
  for (const phase of ['loading', 'error', 'empty', 'no-match']) {
    test(`keeps ${phase} grid state visible at 390px in ${theme}`, async ({ page }, testInfo) => {
      await page.setViewportSize({ width: 390, height: 844 })
      await page.addInitScript(
        ({ theme, phase }) => {
          localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
          const fetch = window.fetch.bind(window)
          let tokenListUnavailable = phase === 'error'
          window.addEventListener(
            'qa:restore-token-list',
            () => {
              tokenListUnavailable = false
            },
            { once: true },
          )
          window.fetch = (input, init) => {
            const url = input instanceof Request ? input.url : String(input)
            if (new URL(url, location.origin).pathname === '/v1/iam/tokens') {
              if (phase === 'loading') return new Promise<Response>(() => {})
              if (tokenListUnavailable) return Promise.reject(new TypeError('Network unavailable'))
            }
            return fetch(input, init)
          }
        },
        { theme, phase },
      )
      await openMockedApp(page, '/admin/access', {
        authenticated: true,
        tokens: phase === 'empty' ? [] : tokens,
      })
      if (phase === 'no-match') await page.getByRole('searchbox').fill('no-matching-token')
      const state =
        phase === 'error'
          ? page.getByRole('alert').locator('.data-grid__state-message')
          : phase === 'loading'
            ? page.locator('.data-grid__state-message')
            : page
                .getByRole('status')
                .filter({ hasText: phase === 'empty' ? 'No tokens yet' : 'No matches' })
      await expect(state).toBeVisible({ timeout: 15_000 })
      await expectInsideViewport(state, 390)
      await expectInsideViewport(state.locator('strong'), 390)
      if (phase === 'error') {
        await expect(state.locator('strong')).toHaveText('Failed to load tokens')
        const retry = state.getByRole('button', { name: 'Try again' })
        await expectInsideViewport(retry, 390)
        await page.setViewportSize({ width: 320, height: 640 })
        const region = page.getByRole('region', { name: 'API tokens' })
        await region.evaluate((node) => (node.scrollLeft = node.scrollWidth))
        await expectInsideViewport(state, 320)
        await expect(retry).toBeInViewport({ ratio: 1 })
        await page.screenshot({ path: testInfo.outputPath(`error-scrolled-${theme}-320.png`) })
        await page.setViewportSize({ width: 390, height: 844 })
        await retry.focus()
        await expect(retry).toBeFocused()
      }
      await expect(page.locator('.data-grid__pagination')).toHaveCount(0)
      if (phase === 'empty') {
        await expect(page.getByRole('table')).toHaveCount(0)
        await expect(page.getByRole('searchbox')).toHaveCount(0)
      } else {
        await expect(page.getByRole('columnheader').first()).toBeVisible()
      }
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390)
      await page.screenshot({ path: testInfo.outputPath(`${phase}-${theme}-390.png`) })
      if (phase === 'error') {
        await page.evaluate(() => window.dispatchEvent(new Event('qa:restore-token-list')))
        const read = page.waitForRequest(
          (request) =>
            request.method() === 'GET' && new URL(request.url()).pathname === '/v1/iam/tokens',
        )
        await page.keyboard.press('Enter')
        await read
        await expect(state).toBeHidden()
        await expect(
          page.getByRole('table').getByText('Row token 00', { exact: true }),
        ).toBeVisible()
      }
    })
  }
}

for (const [viewport, width] of [
  ['desktop', 1280],
  ['mobile', 390],
] as const) {
  test(`tokens use column filters and whole-set search on ${viewport}`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page)
    await page.setViewportSize({ width, height: 844 })
    await openMockedApp(page, '/admin/access', { authenticated: true, tokens })
    const table = page.getByRole('table')
    await expect(table).toBeVisible()
    expect(
      await page.evaluate(() => ({
        width: innerWidth,
        scroll: document.documentElement.scrollWidth,
      })),
      'initial layout',
    ).toEqual({ width, scroll: width })
    const search = page.getByRole('searchbox')
    await expect(search).toHaveCount(1)

    // This value belongs to a row beyond the first 25, not to a loaded page.
    await search.fill('Needle token')
    await expect(table.getByText('Needle token', { exact: true })).toBeVisible()
    await expect(table.getByText('Row token 00', { exact: true })).toHaveCount(0)
    // Search includes the displayed non-name date column as well.
    await search.fill('2037')
    await expect(table.getByText('Needle token', { exact: true })).toBeVisible()
    await search.fill('')

    const header = table.getByRole('columnheader').first()
    await header.getByRole('button', { name: /Sort ascending/ }).click()
    await header.getByRole('button', { name: /Sort descending/ }).click()
    await expect(header).toHaveAttribute('aria-sort', 'descending')
    await expect(page.getByRole('button', { name: /Clear sort$/ })).toHaveCount(1)
    await expect(table.getByRole('columnheader', { name: 'Details', exact: true })).toHaveCount(0)
    await expect(table.getByRole('row').nth(1)).toContainText('Row token 29')

    const status = table.getByRole('columnheader', { name: /Status/i })
    await status.getByRole('button', { name: /Values in Status/ }).click()
    const statusFilter = page.getByRole('dialog', { name: 'Status' })
    const valueSearch = statusFilter.getByRole('searchbox', { name: 'Search values' })
    await valueSearch.click()
    await valueSearch.pressSequentially('active')
    await expect(valueSearch).toBeFocused()
    await expect(statusFilter.getByRole('checkbox')).toHaveCount(1)
    await statusFilter.getByRole('checkbox', { name: /Active/i }).click()
    await page.keyboard.press('Escape')
    await search.fill('revoked')
    await expect(table.getByText('Row token 01', { exact: true })).toHaveCount(0)
    await search.fill('')
    await page.getByRole('button', { name: /Clear column.*Status/ }).click()
    await search.fill('revoked')
    await expect(table).toContainText('revoked')
    await search.fill('')

    await page.screenshot({ path: testInfo.outputPath(`tokens-${viewport}.png`), fullPage: true })
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await issues.assertClean()
  })
}

for (const theme of ['light', 'dark']) {
  for (const width of [1440, 390, 320]) {
    test(`opens token details by row and keyboard at ${width}px in ${theme}`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      const token = {
        ...tokens[0]!,
        principalId: '00000000-0000-4000-8000-000000000001',
        tokenPrefix: 'inrg_***test',
      }
      await page.setViewportSize({ width, height: 844 })
      await page.addInitScript((theme) => {
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
        localStorage.setItem('ironrag.v1.locale', theme === 'dark' ? 'ru' : 'en')
      }, theme)
      await openMockedApp(page, '/admin/access', {
        authenticated: true,
        telemetryConsent: 'denied',
        tokens: [token],
      })
      if (width === 320) {
        await page.addStyleTag({ content: 'html { font-size: 200% }' })
        const header = page.getByRole('columnheader').first()
        await header.getByRole('button', { name: /Sort ascending|По возрастанию/i }).press('Enter')
        await expect(header).toHaveAttribute('aria-sort', 'ascending')
      }

      const opener = page.getByRole('button', { name: token.label, exact: true })
      const row = page.getByRole('row').filter({ has: opener })
      await row.getByRole('cell').nth(1).click()
      const drawer = page.getByRole('dialog', { name: token.label, exact: true })
      const labelInput = drawer.getByRole('textbox', { name: /^(Label|Название)$/ })
      const save = drawer.getByRole('button', { name: /^(Save|Сохранить)$/ })
      const revoke = drawer.getByRole('button', { name: /^(Revoke & delete|Отозвать и удалить)$/ })
      await expect(drawer).toHaveAccessibleDescription(token.tokenPrefix)
      await expect(drawer.getByText(token.principalId, { exact: true })).toBeVisible()
      await expect(drawer.locator('input[type=date]')).toBeVisible()
      await expect(save).toBeDisabled()
      await expectInsideViewport(drawer, width)
      await expect(save).toBeInViewport()
      await expect(revoke).toBeInViewport()
      await expectInsideViewport(save, width)
      await expectInsideViewport(revoke, width)
      await drawer.screenshot({
        path: testInfo.outputPath(`token-inspector-${theme}-${width}.png`),
      })

      await labelInput.fill('Edited fixture')
      await expect(save).toBeEnabled()
      await revoke.click()
      const confirm = page.getByRole('dialog', {
        name: /^(Revoke and delete token|Отозвать и удалить токен)$/,
      })
      await expect(confirm.getByRole('button', { name: /^(Cancel|Отменить)$/ })).toBeFocused()
      await expect(confirm).toContainText(token.label)
      if (width === 320) {
        await page.setViewportSize({ width, height: 320 })
        const cancel = confirm.getByRole('button', { name: /^(Cancel|Отменить)$/ })
        await expect(cancel).toBeInViewport({ ratio: 1 })
        await page.keyboard.press('Tab')
        const action = confirm.getByRole('button', {
          name: /^(Revoke & delete|Отозвать и удалить)$/,
        })
        await expect(action).toBeFocused()
        await expect(action).toBeInViewport({ ratio: 1 })
        expect(await confirm.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0)
        await page.screenshot({ path: testInfo.outputPath('revoke-zoom.png') })
        await page.keyboard.press('Escape')
        await page.setViewportSize({ width, height: 844 })
      } else {
        await confirm.getByRole('button', { name: /^(Cancel|Отменить)$/ }).click()
      }
      await expect(confirm).toHaveCount(0)
      await expect(labelInput).toHaveValue('Edited fixture')
      if (width === 320) {
        await expect(revoke).toBeFocused()
        await page.keyboard.press('Escape')
      } else {
        await drawer.getByRole('button', { name: /^(Close|Закрыть)$/ }).click()
      }
      await expect(drawer).toHaveCount(0)

      await opener.press('Enter')
      await expect(labelInput).toHaveValue(token.label)
      await page.keyboard.press('Escape')
      await expect(drawer).toHaveCount(0)
      await expect(opener).toBeFocused()
      await expect(opener).toBeInViewport({ ratio: 1 })
      await issues.assertClean()
    })
  }
}

test('a column filter is keyboard reachable and Escape returns focus to its trigger', async ({
  page,
}) => {
  await openMockedApp(page, '/admin/access', { authenticated: true, tokens })
  const table = page.getByRole('table')
  const filter = table
    .getByRole('columnheader')
    .first()
    .getByRole('button', { name: /Values in/ })
  await filter.focus()
  await page.keyboard.press('Enter')
  await expect(page.getByRole('dialog')).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(filter).toBeFocused()
})
