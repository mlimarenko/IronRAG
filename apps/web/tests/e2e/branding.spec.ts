import { expect, test } from '@playwright/test'

import { openMockedApp, watchBrowserIssues } from './mock-app'

const displayName = 'Team Knowledge'
const longName = 'W'.repeat(120)

test('uses deployment branding in shell, translations and browser metadata', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  await openMockedApp(page, '/dashboard', {
    authenticated: true,
    branding: {
      displayName,
      logoUrl: '/favicon.svg?brand=logo',
      iconUrl: '/favicon.svg?brand=icon',
      faviconUrl: '/favicon.svg?brand=favicon',
    },
  })
  await expect(page.locator('.dashboard-metrics')).toBeVisible()
  const consent = page.getByTestId('analytics-consent')
  await expect(consent).toBeVisible()
  const shellFitsAboveConsent = async () => {
    const shellBounds = await page.locator('.app-shell').boundingBox()
    const consentBounds = await consent.boundingBox()
    return (
      !!shellBounds && !!consentBounds && shellBounds.y + shellBounds.height <= consentBounds.y + 1
    )
  }
  await expect.poll(shellFitsAboveConsent).toBe(true)
  await expect(page).toHaveTitle(`Dashboard | ${displayName}`)
  await expect(page.locator('.sidebar .brand')).toHaveAttribute('aria-label', displayName)
  await expect(page.locator('.sidebar .brand-mark')).toHaveAttribute(
    'src',
    '/favicon.svg?brand=logo',
  )
  // IRG-517 mirrors the Piping status bar: plain build version, then the
  // GitHub and API-docs links. The deployment display name is asserted on the
  // shell, not in the footer.
  const footerBuild = page.locator('.shell-footer__build')
  await expect(footerBuild).toHaveText(/^v\d+\.\d+\.\d+/)
  await expect(page.locator('.shell-footer__link', { hasText: 'GitHub' })).toHaveAttribute(
    'href',
    'https://github.com/mlimarenko/IronRAG',
  )
  await expect(page.locator('.shell-footer__link', { hasText: 'API docs' })).toHaveAttribute(
    'href',
    '/swagger.html',
  )
  await expect(page.locator('link[rel="icon"]')).toHaveAttribute(
    'href',
    '/favicon.svg?brand=favicon',
  )
  await page.locator('.sidebar .brand-mark').click()
  await expect(page.getByRole('button', { name: 'Expand navigation' })).toHaveAttribute(
    'aria-expanded',
    'false',
  )
  await expect(page.locator('.sidebar .brand-mark')).toHaveAttribute(
    'src',
    '/favicon.svg?brand=icon',
  )
  await page.screenshot({ path: testInfo.outputPath('branding-with-consent.png'), fullPage: true })

  await page.setViewportSize({ width: 390, height: 844 })
  await expect(consent).toBeVisible()
  await expect.poll(shellFitsAboveConsent).toBe(true)
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await page.screenshot({
    path: testInfo.outputPath('branding-with-consent-mobile.png'),
    fullPage: true,
  })
  await consent.getByRole('button', { name: 'Decline', exact: true }).focus()
  const preferenceUpdate = page.waitForResponse(
    (response) =>
      new URL(response.url()).pathname === '/v1/iam/preferences' &&
      response.request().method() === 'PUT',
  )
  await page.keyboard.press('Enter')
  await expect(consent).toHaveCount(0)
  const response = await preferenceUpdate
  expect(response.ok()).toBe(true)
  expect(await response.json()).toMatchObject({ telemetryConsent: 'denied' })

  await page.goto('/unrecognized-route?mocks=1')
  await expect(page.getByRole('heading', { level: 1 })).toContainText(displayName)
  await issues.assertClean()
})

for (const { locale, documents, graph } of [
  { locale: 'en', documents: 'Documents', graph: 'Graph' },
  { locale: 'ru', documents: 'Документы', graph: 'Граф' },
]) {
  test(`updates the branded tab title when navigating in ${locale}`, async ({ page }) => {
    await page.addInitScript((value) => localStorage.setItem('ironrag.v1.locale', value), locale)
    await openMockedApp(page, '/documents', {
      authenticated: true,
      branding: { displayName },
    })
    await expect(page).toHaveTitle(`${documents} | ${displayName}`)
    await page.locator('.sidebar').getByRole('link', { name: graph, exact: true }).click()
    await expect(page).toHaveURL(/\/graph$/)
    await expect(page).toHaveTitle(`${graph} | ${displayName}`)
    await page.goBack()
    await expect(page).toHaveURL(/\/documents(?:\?|$)/)
    await expect(page.locator('.documents-page')).toBeVisible()
    await expect(
      page.getByRole('heading', { level: 1, name: documents, exact: true }),
    ).toBeVisible()
    await expect(page).toHaveTitle(`${documents} | ${displayName}`)
  })
}

test('uses deployment name and logo on the login screen', async ({ page }) => {
  const issues = watchBrowserIssues(page)
  await openMockedApp(page, '/login', {
    authenticated: false,
    branding: { displayName, logoUrl: '/favicon.svg?brand=logo' },
  })
  await expect(page.locator('.login-header .brand')).toHaveAttribute('aria-label', displayName)
  await expect(page.getByRole('heading', { level: 1, name: 'Sign in' })).toBeVisible()
  await expect(page.locator('.login-header .brand-mark')).toHaveAttribute(
    'src',
    '/favicon.svg?brand=logo',
  )
  await issues.assertClean()
})

test('truncates long deployment names without pushing the shell beyond its viewport', async ({
  page,
}) => {
  await page.setViewportSize({ width: 900, height: 1000 })
  await openMockedApp(page, '/dashboard', {
    authenticated: true,
    branding: { displayName: longName },
  })
  await expect(page.locator('.dashboard-metrics')).toBeVisible()
  const label = page.locator('.sidebar .brand-type')
  await expect(label).not.toHaveAttribute('title')
  await label.hover()
  await expect(page.getByRole('tooltip')).toHaveText(`${longName}: Collapse navigation`)
  await page.keyboard.press('Escape')
  await expect(page.getByRole('tooltip')).toHaveCount(0)
  const boundaries = await label.evaluate((element) => ({
    labelRight: element.getBoundingClientRect().right,
    containerRight: element.closest('.sidebar-brand')!.getBoundingClientRect().right,
    documentWidth: document.documentElement.scrollWidth,
    viewportWidth: document.documentElement.clientWidth,
  }))
  expect(boundaries.labelRight).toBeLessThanOrEqual(boundaries.containerRight)
  expect(boundaries.documentWidth).toBeLessThanOrEqual(boundaries.viewportWidth)

  await page.setViewportSize({ width: 390, height: 844 })
  await page.locator('.topbar .mobile-menu').click()
  await expect(page.locator('.mobile-drawer')).toBeVisible()
  const drawer = await page.locator('.mobile-drawer').evaluate((element) => ({
    labelRight: element.querySelector('.brand-type')!.getBoundingClientRect().right,
    closeLeft: element.querySelector('.sidebar-brand > svg')!.getBoundingClientRect().left,
  }))
  expect(drawer.labelRight).toBeLessThanOrEqual(drawer.closeLeft - 8)
  await page.keyboard.press('Escape')
  await page.goto('/unrecognized-route?mocks=1')
  await expect(page.getByRole('heading', { level: 1 })).toContainText(longName)
  for (const width of [390, 1440]) {
    await page.setViewportSize({ width, height: 1000 })
    const content = await page.locator('.page-content').evaluate((element) => ({
      clientWidth: element.clientWidth,
      scrollWidth: element.scrollWidth,
    }))
    expect(content.scrollWidth).toBeLessThanOrEqual(content.clientWidth)
  }
})

test('keeps a long deployment name inside the login form on desktop and mobile', async ({
  page,
}) => {
  await openMockedApp(page, '/login', {
    authenticated: false,
    branding: { displayName: longName },
  })
  await expect(page.getByRole('heading', { level: 1, name: 'Sign in' })).toBeVisible()
  for (const width of [1440, 390]) {
    await page.setViewportSize({ width, height: 900 })
    const content = await page.evaluate(() => ({
      clientWidth: document.documentElement.clientWidth,
      scrollWidth: document.documentElement.scrollWidth,
    }))
    expect(content.scrollWidth).toBeLessThanOrEqual(content.clientWidth)
  }
})

test('rejects invalid branding without rendering the application or raw configuration', async ({
  page,
}) => {
  const pageErrors: string[] = []
  page.on('pageerror', (error) => pageErrors.push(error.message))
  await openMockedApp(page, '/login', {
    branding: { displayName, logoUrl: 'javascript:alert(1)' },
  })
  await expect(page.getByRole('heading', { name: 'Something went wrong.' })).toBeVisible()
  await expect(page.locator('.app-shell, .login-form')).toHaveCount(0)
  await expect(page.getByText('javascript:alert(1)', { exact: false })).toHaveCount(0)
  expect(pageErrors).toEqual([])
})
