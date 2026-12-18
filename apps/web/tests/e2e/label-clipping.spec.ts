import { expect, test, type Page } from '@playwright/test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

import { openMockedApp, waitForRouteData, watchBrowserIssues } from './mock-app'

const componentsCss = readFileSync(resolve(process.cwd(), 'src/styles/components.css'), 'utf8')

const BADGE_LABEL = 'Недоступно: провайдер отключён'

/**
 * A squeezed model-name column: a flex row narrow enough that
 * the badge has to shrink. `.fixed` is the shipped `<Badge>` output — the label
 * is a real child, so `text-overflow` lands on the box that holds the text.
 * `.legacy` is the same badge with a bare text child, which is an anonymous
 * flex item and therefore hard-clips even with the ellipsis declared on the
 * badge; it is the rendered control that proves which one buys the ellipsis.
 */
const fixture = `
  <body>
    <div class="clip-row fixed">
      <span class="badge badge--warning"><span class="badge__label">${BADGE_LABEL}</span></span>
    </div>
    <div class="clip-row legacy">
      <span class="badge badge--warning">${BADGE_LABEL}</span>
    </div>
  </body>
`

async function openFixture(page: Page, width: number, height: number) {
  await page.setViewportSize({ width, height })
  await page.setContent(`<!doctype html><style>${componentsCss}
    body { margin: 0; }
    .clip-row { display: flex; align-items: center; gap: 7px; width: 110px; margin: 8px; }
  </style>${fixture}`)
}

async function labelMetrics(page: Page) {
  return page.locator('.fixed .badge__label').evaluate((node) => {
    const style = getComputedStyle(node)
    return {
      clientWidth: (node as HTMLElement).clientWidth,
      scrollWidth: (node as HTMLElement).scrollWidth,
      textOverflow: style.textOverflow,
      overflow: style.overflow,
    }
  })
}

test('a squeezed badge ellipsizes its label instead of cutting it mid-glyph', async ({ page }) => {
  await openFixture(page, 1280, 720)

  const metrics = await labelMetrics(page)
  expect(metrics.scrollWidth, 'label text wider than its box').toBeGreaterThan(metrics.clientWidth)
  expect(metrics.textOverflow).toBe('ellipsis')
  expect(metrics.overflow).toBe('hidden')

  // The control keeps a bare text child: no label box, so no ellipsis. This is
  // what the fixed markup buys, not the declaration on the badge alone.
  await expect(page.locator('.legacy .badge__label')).toHaveCount(0)

  await page.screenshot({ path: 'test-results/label-qa/badge-desktop-1280.png' })
})

test('the badge stays inside a narrow viewport without sideways scroll', async ({ page }) => {
  await openFixture(page, 390, 844)

  const metrics = await labelMetrics(page)
  expect(metrics.scrollWidth).toBeGreaterThan(metrics.clientWidth)
  expect(metrics.textOverflow).toBe('ellipsis')

  const overflow = await page.evaluate(() => ({
    clientWidth: document.documentElement.clientWidth,
    scrollWidth: document.documentElement.scrollWidth,
  }))
  expect(overflow.scrollWidth, 'document element horizontal overflow').toBeLessThanOrEqual(
    overflow.clientWidth,
  )

  await page.screenshot({ path: 'test-results/label-qa/badge-narrow-390.png' })
})

async function expectMcpActionLabelsFit(page: Page) {
  const spills = await page
    .locator(
      '.mcp-guide .settings-row__identity, .mcp-endpoints code, .system-health .badge__label',
    )
    .evaluateAll((rows) =>
      rows.flatMap((row) => {
        const container = row as HTMLElement
        // A focused descendant can scroll even an overflow:hidden ancestor.
        // Measure the initial view, not that accidental programmatic rescue.
        container.scrollLeft = 0
        const bounds = container.getBoundingClientRect()
        const left = Math.max(bounds.left + container.clientLeft, 0)
        const right = Math.min(bounds.right, innerWidth)
        const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT)
        const clipped: string[] = []
        while (walker.nextNode()) {
          const text = walker.currentNode
          if (!text.textContent?.trim()) continue
          const range = document.createRange()
          range.selectNodeContents(text)
          if (
            Array.from(range.getClientRects()).some(
              (rect) => rect.left < left - 0.5 || rect.right > right + 0.5,
            )
          ) {
            clipped.push(text.textContent)
          }
        }
        return clipped
      }),
    )
  expect(spills, 'MCP header text clipped by its container').toEqual([])
  const overflow = await page
    .locator('html, main, .system-page, .mcp-guide, .settings-row')
    .evaluateAll((nodes) =>
      nodes.filter((node) => node.scrollWidth > node.clientWidth + 1).map((node) => node.className),
    )
  expect(overflow).toEqual([])
}

for (const locale of ['ru', 'en']) {
  for (const fontSize of [16, 32]) {
    test(`MCP action labels remain readable in ${locale} at ${fontSize}px`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      const theme = locale === 'ru' ? 'light' : 'dark'
      await page.addInitScript(
        ({ locale, theme }) => {
          localStorage.setItem('ironrag.v1.locale', locale)
          localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
        },
        { locale, theme },
      )
      await waitForRouteData(
        page,
        () =>
          openMockedApp(page, '/admin/system', {
            authenticated: true,
            telemetryConsent: 'denied',
          }),
        (url) => url.pathname === '/v1/ready',
      )
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      const guide = page.locator('.mcp-guide')
      const promptName = locale === 'ru' ? 'Системный промпт' : 'System prompt preview'
      const prompt = guide.getByRole('button', { name: promptName, exact: true })
      await expect(prompt).toBeVisible()
      const configs = guide.getByRole('listitem')
      expect(await configs.count()).toBeGreaterThan(1)
      for (const row of await configs.all()) {
        const name = await row.getAttribute('aria-label')
        const copy = locale === 'ru' ? 'Копировать' : 'Copy'
        const config = locale === 'ru' ? 'Копировать конфигурацию' : 'Copy configuration'
        await expect(
          row.getByRole('button', { name: `${name === promptName ? copy : config}: ${name}` }),
        ).toBeVisible()
      }
      await page.addStyleTag({ content: `html { font-size: ${fontSize}px; }` })

      for (const width of [1440, 900, 768, 390, 320]) {
        await page.setViewportSize({ width, height: 1080 })
        await expectMcpActionLabelsFit(page)
        if (width === 1440 || width === 320) {
          await page.screenshot({ path: testInfo.outputPath(`system-${width}.png`) })
        }
      }

      const first = configs.first()
      const toggle = first.getByRole('button', { expanded: false })
      await toggle.focus()
      await page.keyboard.press('Enter')
      await expect(first.locator('pre')).toBeVisible()
      await prompt.click()
      await expect(guide.getByText('Use the configured library to ground answers.')).toBeVisible()
      await page.screenshot({ path: testInfo.outputPath('prompt.png') })
      await first.getByRole('button', { expanded: true }).click()
      await expect(first.locator('pre')).toBeHidden()
      await expectMcpActionLabelsFit(page)
      await issues.assertClean()
    })
  }
}

for (const width of [1000, 1440]) {
  test(`a long page-header action keeps one line at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 800 })
    await openMockedApp(page, '/admin/audit', { authenticated: true, audit: { items: [] } })

    const button = page.getByRole('button', { name: 'Export current page (0)' })
    await expect(button).toBeVisible()
    const box = await button.boundingBox()
    expect(box?.height ?? 0).toBeLessThan(48)
  })
}
