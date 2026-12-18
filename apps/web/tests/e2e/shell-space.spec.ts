import { expect, test, type Locator, type Page } from '@playwright/test'

import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { openMockedApp, watchBrowserIssues } from './mock-app'

const GITHUB = 'https://github.com/mlimarenko/IronRAG'
const API = '/swagger.html'
const RELEASE = 'https://example.test/release'
const VERSION = /^v\d+\.\d+\.\d+(?:-rc\.\d+)?$/
const SCOPE_DIALOG = {
  en: 'Switch workspace & library',
  ru: 'Сменить пространство и библиотеку',
}

const workspace = {
  id: 'workspace-alpha',
  name: 'Рабочее пространство по умолчанию',
  slug: 'default',
}
const otherWorkspace = { id: 'workspace-other', name: 'Другое пространство', slug: 'other' }
const library = catalogLibrary({
  displayName: 'Библиотека по умолчанию',
  id: 'library-demo-1',
  slug: 'default-library',
  workspaceId: workspace.id,
})
const english = {
  library: catalogLibrary({
    displayName: 'Default library',
    id: 'library-en',
    slug: 'default-library-en',
    workspaceId: 'workspace-en',
  }),
  workspace: { id: 'workspace-en', name: 'Default workspace', slug: 'default' },
}
const longLibrary = catalogLibrary({
  displayName:
    'Библиотека с очень длинным названием для проверки приоритета пространства и читаемой области в тонком окне реестра и графа',
  id: 'library-long',
  slug: 'long-library',
  workspaceId: workspace.id,
})

async function setView(page: Page, width: number, theme: string, locale = 'ru') {
  await page.setViewportSize({ width, height: width === 320 ? 640 : 900 })
  await page.addInitScript(
    ({ locale, theme }) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      localStorage.setItem('ironrag.v1.locale', locale)
    },
    { locale, theme },
  )
}

async function mockReleaseUpdate(page: Page) {
  await page.addInitScript(() => {
    const original = window.fetch.bind(window)
    window.fetch = (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (
        request.method === 'GET' &&
        new URL(request.url, location.origin).pathname === '/v1/version/latest'
      ) {
        return Promise.resolve(
          new Response(
            JSON.stringify({
              checkedAt: '2026-12-12T00:00:00.000Z',
              currentVersion: '0.6.6',
              latestVersion: '0.7.0',
              releaseUrl: 'https://example.test/release',
              repositoryUrl: 'https://github.com/mlimarenko/IronRAG',
              status: 'update_available',
            }),
            { headers: { 'Content-Type': 'application/json' }, status: 200 },
          ),
        )
      }
      return original(input, init)
    }
  })
}

async function failSessionAfterBoot(page: Page) {
  await page.addInitScript(() => {
    const original = window.fetch.bind(window)
    let reads = 0
    window.fetch = (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (
        request.method === 'GET' &&
        new URL(request.url, location.origin).pathname === '/v1/iam/context'
      ) {
        reads += 1
        if (reads > 2) return Promise.reject(new TypeError('Session resolve failed'))
      }
      return original(input, init)
    }
  })
}

function footerLink(page: Page, href: string) {
  return page.locator(`.shell-footer a[href="${href}"]`)
}

async function box(locator: Locator) {
  const measured = await locator.boundingBox()
  expect(measured).not.toBeNull()
  return measured!
}

async function expectNoOverflow(page: Page, width: number) {
  expect(
    await page.evaluate(() => ({
      scroll: document.documentElement.scrollWidth,
      width: innerWidth,
    })),
  ).toEqual({ scroll: width, width })
}

async function expectFooter(page: Page, scenario: Scenario, update: boolean) {
  await expect(page.locator('.shell-footer__build')).toHaveText(VERSION)
  const links = update ? [RELEASE, GITHUB, API] : [GITHUB, API]
  const linkBoxes = await Promise.all(
    links.map(async (href) => {
      const linkBox = await box(footerLink(page, href))
      expect(linkBox.width).toBeGreaterThanOrEqual(24)
      expect(linkBox.height).toBeGreaterThanOrEqual(24)
      return linkBox
    }),
  )
  const dividers = await page
    .locator('.shell-footer__divider')
    .evaluateAll((nodes) => nodes.map((node) => getComputedStyle(node).display))
  expect(dividers).toHaveLength(2)
  expect(dividers.every((display) => display === (scenario.width === 320 ? 'none' : 'block'))).toBe(
    true,
  )
  const footer = await box(page.locator('.shell-footer'))
  if (scenario.font && scenario.font > 100) {
    expect(footer.height).toBeGreaterThan(36)
    for (let i = 0; i < linkBoxes.length; i++) {
      const a = linkBoxes[i]!
      for (let j = i + 1; j < linkBoxes.length; j++) {
        const b = linkBoxes[j]!
        const overlap =
          b.x < a.x + a.width && a.x < b.x + b.width && b.y < a.y + a.height && a.y < b.y + b.height
        expect(overlap).toBe(false)
      }
    }
  } else {
    expect(footer.height).toBeLessThanOrEqual(36)
  }
  await footerLink(page, GITHUB).focus()
  await page.keyboard.press('Tab')
  await expect(footerLink(page, API)).toBeFocused()
}

async function expectContext(page: Page, width: number, name: string) {
  const context = page.getByRole('button', { name, exact: true })
  await expect(context).toBeVisible()
  const metrics = await context.evaluate((node) => {
    const measure = (child: Element | null) =>
      child
        ? {
            client: child.clientWidth,
            display: getComputedStyle(child).display,
            scroll: child.scrollWidth,
          }
        : null
    return {
      kicker: measure(node.querySelector('.context-kicker')),
      library: measure(node.querySelector('strong')),
    }
  })
  if (width > 320) {
    expect(metrics.kicker?.scroll).toBeLessThanOrEqual(metrics.kicker?.client ?? 0)
    expect(metrics.library?.scroll).toBeLessThanOrEqual(metrics.library?.client ?? 0)
  } else {
    expect(metrics.kicker?.display).toBe('none')
    await expect(page.locator('.topbar .mobile-menu')).toBeVisible()
  }
  const contextBox = await box(context)
  const searchBox = await box(page.locator('.command-trigger'))
  const accountBox = await box(page.locator('.account-trigger'))
  expect(contextBox.x + contextBox.width).toBeLessThanOrEqual(searchBox.x)
  expect(searchBox.x + searchBox.width).toBeLessThanOrEqual(accountBox.x)
  expect(accountBox.x + accountBox.width).toBeLessThanOrEqual(width)
  return context
}

async function expectScopeDialog(context: Locator, page: Page, label: string) {
  await context.focus()
  await page.keyboard.press('Enter')
  await expect(page.getByRole('dialog', { name: label })).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(context).toBeFocused()
}

type Scenario = {
  banner?: boolean
  font?: number
  id: string
  library?: typeof library
  locale?: string
  long?: boolean
  theme: string
  width: number
  workspace?: typeof workspace
}

const scenarios: Scenario[] = ['light', 'dark'].flatMap((theme) => [
  { id: `desktop-${theme}`, theme, width: 1440 },
  { id: `narrow-${theme}`, theme, width: 320 },
  { font: 200, id: `zoom-${theme}`, theme, width: 320 },
  { banner: true, font: 200, id: `banner-${theme}`, theme, width: 320 },
])
scenarios.push(
  { id: 'english', locale: 'en', theme: 'light', width: 1440, ...english },
  { id: 'long-library', library: longLibrary, long: true, theme: 'light', width: 1024 },
)

for (const scenario of scenarios) {
  test.describe(`shell ${scenario.id}`, () => {
    test.use({ hasTouch: scenario.width === 320, reducedMotion: 'reduce' })

    test('keeps the layout usable', async ({ page }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: !scenario.banner })
      await setView(page, scenario.width, scenario.theme, scenario.locale)
      if (scenario.banner) {
        await failSessionAfterBoot(page)
        await mockReleaseUpdate(page)
      }
      const activeWorkspace = scenario.workspace ?? workspace
      await openMockedApp(page, '/admin/webhooks', {
        authenticated: true,
        libraries: [scenario.library ?? library],
        telemetryConsent: 'denied',
        webhooks: [],
        workspaces: scenario.banner ? [activeWorkspace, otherWorkspace] : [activeWorkspace],
      })
      await expect(page.getByRole('heading', { level: 1 })).toBeVisible()
      if (scenario.font)
        await page.addStyleTag({ content: `html { font-size: ${scenario.font}%; }` })

      const name = `${activeWorkspace.name} / ${(scenario.library ?? library).displayName}`
      const dialogName = SCOPE_DIALOG[scenario.locale === 'en' ? 'en' : 'ru']
      const context = page.getByRole('button', { name, exact: true })
      if (scenario.long) {
        await expect(context).toBeVisible()
        await expect(page.locator('.context-divider')).toHaveCount(0)
        const metrics = await context.evaluate((node) => {
          const kicker = node.querySelector<HTMLElement>('.context-kicker')
          return {
            kicker: kicker?.clientWidth ?? 0,
            kickerText: kicker?.scrollWidth ?? 0,
            library: node.querySelector<HTMLElement>('strong')?.clientWidth ?? 0,
          }
        })
        expect(metrics.kicker).toBeLessThan(metrics.kickerText)
        expect(metrics.library).toBeGreaterThan(100)
      } else {
        await expectContext(page, scenario.width, name)
      }
      if (scenario.banner) {
        await context.focus()
        await page.keyboard.press('Enter')
        const dialog = page.getByRole('dialog', { name: dialogName })
        await expect(dialog).toBeVisible()
        await dialog.getByRole('option', { name: otherWorkspace.name, exact: true }).click()
        await page.keyboard.press('Escape')
        await expect(page.locator('.degraded-banner')).toBeVisible()
      } else {
        await expectScopeDialog(context, page, dialogName)
      }
      await expectFooter(page, scenario, !!scenario.banner)
      await expectNoOverflow(page, scenario.width)
      await page.screenshot({ path: testInfo.outputPath(`${scenario.id}.png`) })
      await issues.assertClean()
    })
  })
}
