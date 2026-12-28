import { expect, test } from '@playwright/test'
import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import documentGridItems from '../../src/shared/api/mocks/fixtures/document-grid'
import { shellViewerFixture } from '../../src/shared/api/mocks/fixtures/iam-session-resolve'
import opsLibraryDashboard from '../../src/shared/api/mocks/fixtures/ops-library-dashboard'

import {
  chooseOption,
  contrast,
  expectSelectToFit,
  openLibraryBindings,
  openMockedApp,
  watchBrowserIssues,
} from './mock-app'

async function graphFixture() {
  const fixtureModule = './graph-fixture.mjs'
  const { buildFixtureTopology, topologyToNdjsonFrames } = await import(fixtureModule)
  const topology = buildFixtureTopology({ nodeCount: 30, edgeCount: 20 })
  const concepts = topology.entities.filter((node: { type: string }) => node.type === 'concept')
  concepts[0].subType = 'configurationwithalongunbrokenname'
  concepts[0].label = 'Chosen node'
  for (let i = 1; i < 8; i++) concepts[i].subType = `group_${i}`
  return (
    topologyToNdjsonFrames(topology)
      .map((frame: unknown) => JSON.stringify(frame))
      .join('\n') + '\n'
  )
}

test('keeps Russian graph types and reset on one line with large counts', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.addInitScript(() => {
    localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
    localStorage.setItem('ironrag.v1.locale', 'ru')
  })
  const fixtureModule = './graph-fixture.mjs'
  const { buildFixtureTopology, topologyToNdjsonFrames } = await import(fixtureModule)
  const topology = buildFixtureTopology({ nodeCount: 3000, edgeCount: 100 })
  topology.entities.forEach((node: { type: string; subType: string }, index: number) => {
    node.type = index < 1500 ? 'natural' : 'organization'
    node.subType = `group_${index % 5}`
  })
  await openMockedApp(page, '/graph', {
    authenticated: true,
    graphNdjson:
      topologyToNdjsonFrames(topology)
        .map((frame: unknown) => JSON.stringify(frame))
        .join('\n') + '\n',
    dashboard: opsLibraryDashboard({
      graph: { ...opsLibraryDashboard().graph, nodeCount: 3000, edgeCount: 100 },
    }),
  })
  const legend = page.locator('.graph-legend')
  const heading = legend.locator('.graph-legend__heading')
  await expect(legend.getByText('Природный', { exact: true })).toBeVisible()
  const height = (await heading.boundingBox())!.height
  await legend.getByRole('button', { name: /^Документ / }).click()
  const reset = legend.getByRole('button', { name: 'Сбросить' })
  await expect(reset).toBeVisible()
  expect((await heading.boundingBox())!.height).toBe(height)
  for (const type of ['Природный', 'Организация']) {
    const label = legend.getByText(type, { exact: true })
    expect(
      await label.evaluate(
        (el) => el.clientHeight <= parseFloat(getComputedStyle(el).lineHeight) + 1,
      ),
    ).toBe(true)
  }
  await legend.screenshot({ path: testInfo.outputPath('legend-ru.png') })
  await reset.click()
  await expect(reset).toBeHidden()
  await issues.assertClean()
})

for (const theme of ['light', 'dark'] as const) {
  test(`keeps the graph usable during processing in ${theme}`, async ({ page }, testInfo) => {
    const issues = watchBrowserIssues(page)
    await page.setViewportSize({ width: theme === 'dark' ? 1440 : 390, height: 860 })
    await page.addInitScript((value) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
      localStorage.setItem('ironrag.v1.locale', 'ru')
    }, theme)
    await openMockedApp(page, '/graph', {
      authenticated: true,
      graphNdjson: await graphFixture(),
      graphUpdating: true,
      dashboard: opsLibraryDashboard({
        graph: { ...opsLibraryDashboard().graph, status: 'stale' },
      }),
    })
    await expect(page.getByText(/Показана часть графа/)).toBeVisible()
    await expect(page.locator('.graph-canvas__gl')).toBeVisible()
    await expect(page.getByRole('alert')).toHaveCount(0)
    await page.getByRole('button', { name: 'Вписать граф' }).click()
    await page.getByRole('searchbox').fill('Handbook')
    await expect(page.locator('.graph-counts')).toContainText('скрыто')
    await page.getByRole('searchbox').clear()
    await expect(page.locator('.graph-counts')).not.toContainText('скрыто')
    await page.screenshot({ path: testInfo.outputPath(`preview-${theme}.png`) })
    await issues.assertClean()
  })

  for (const width of [1440, 820, 320]) {
    test(`selects graph nodes by keyboard at ${width}px in ${theme}`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page)
      await page.setViewportSize({ width, height: 800 })
      await page.addInitScript((value) => {
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(value))
        localStorage.setItem('ironrag.v1.locale', 'en')
      }, theme)
      const graphNdjson = await graphFixture()
      const frames = graphNdjson
        .trim()
        .split('\n')
        .map((line) => JSON.parse(line))
      const chosen = frames
        .find((frame) => frame.s === 'nodes')
        .d.find((node: { l: string }) => node.l === 'Chosen node')
      const ids = frames.find((frame) => frame.s === 'id_map').m
      const entityId = Object.keys(ids).find((id) => ids[id] === chosen.i)!
      const timestamp = '2026-01-01T00:00:00Z'
      await openMockedApp(page, '/graph', {
        authenticated: true,
        graphNdjson,
        graphEntity: {
          entity: {
            entityId,
            libraryId: catalogLibrary().id,
            canonicalLabel: chosen.l,
            entityType: chosen.t,
            entityState: chosen.es,
            supportCount: chosen.s,
            aliases: [],
            freshnessGeneration: 1,
            createdAt: timestamp,
            updatedAt: timestamp,
            summary: 'Details from the selected entity',
          },
          graphEvidenceSummary: {
            blockBackedCount: 0,
            chunkBackedCount: 0,
            evidenceCount: 0,
            factBackedCount: 0,
          },
          mentionEdges: [],
          mentionedChunks: [],
          supportingEvidence: [],
          supportingEvidenceEdges: [],
          supportingTypedFacts: [],
        },
        dashboard: opsLibraryDashboard({
          graph: { ...opsLibraryDashboard().graph, nodeCount: 30, edgeCount: 20 },
        }),
      })
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      const search = page.getByRole('searchbox', { name: 'Search nodes' })
      await expect(search).toBeEnabled()
      const canvas = page.locator('.graph-canvas__gl')
      await canvas.scrollIntoViewIfNeeded()
      await expect
        .poll(() =>
          canvas.evaluate((el) => {
            const rect = el.getBoundingClientRect()
            return (
              document.elementFromPoint(
                rect.left + rect.width / 2,
                Math.min(rect.bottom - 10, innerHeight - 10),
              ) === el
            )
          }),
        )
        .toBe(true)
      await search.focus()
      await expect(search).toHaveCSS('outline-style', 'solid')
      const colors = await search.evaluate((input) => {
        const style = getComputedStyle(input)
        return { text: style.color, background: style.backgroundColor, focus: style.outlineColor }
      })
      expect(contrast(colors.text, colors.background)).toBeGreaterThanOrEqual(4.5)
      expect(contrast(colors.focus, colors.background)).toBeGreaterThanOrEqual(3)
      await search.fill('Chosen node')
      await page.screenshot({ path: testInfo.outputPath('graph-keyboard.png') })
      await search.press('Enter')
      const inspector = page.locator('.graph-inspector')
      await expect(inspector.locator('h2')).toHaveText('Chosen node')
      await expect(inspector.locator('.node-summary')).toHaveText(
        'Details from the selected entity',
      )
      expect(new URL(page.url()).searchParams.get('nodeId')).toBe(entityId)
      await expect(search).toBeFocused()
      const searchBounds = (await search.boundingBox())!
      const inspectorBox = (await inspector.boundingBox())!
      expect(searchBounds.y + searchBounds.height).toBeLessThanOrEqual(inspectorBox.y)
      await page.screenshot({ path: testInfo.outputPath('graph-inspector-focus.png') })
      await inspector.getByRole('button', { name: 'Close', exact: true }).focus()
      await page.keyboard.press('Escape')
      await expect(inspector).toBeHidden()
      await expect(search).toBeFocused()
      await search.press('Enter')
      await expect(inspector.locator('h2')).toHaveText('Chosen node')
      await page.keyboard.press('Escape')
      await page.keyboard.press('Tab')
      await expect(search).not.toBeFocused()
      await search.clear()
      await canvas.scrollIntoViewIfNeeded()
      const box = (await canvas.boundingBox())!
      const x = box.x + box.width / 2
      const y = box.y + box.height - 16
      await page.mouse.move(x, y)
      const beforeZoom = await canvas.screenshot()
      await page.mouse.wheel(0, -180)
      await expect.poll(async () => !(await canvas.screenshot()).equals(beforeZoom)).toBe(true)
      const beforePan = await canvas.screenshot()
      await page.mouse.down()
      await page.mouse.move(x + 40, y - 45, { steps: 6 })
      await page.mouse.up()
      await expect.poll(async () => !(await canvas.screenshot()).equals(beforePan)).toBe(true)
      await expect(inspector).toBeHidden()
      await search.fill('no-such-node')
      await search.press('Enter')
      await expect(inspector).toBeHidden()
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(
        true,
      )
      await issues.assertClean()
    })
  }
}

for (const width of [1440, 820, 390, 320]) {
  test(`keeps graph controls usable at ${width}px`, async ({ page }) => {
    const issues = watchBrowserIssues(page)
    await page.setViewportSize({ width, height: 844 })
    const { graph, documentMetrics } = opsLibraryDashboard()
    const mobile = width <= 600
    await page.emulateMedia({ colorScheme: mobile ? 'dark' : 'light', reducedMotion: 'reduce' })
    await openMockedApp(page, '/graph', {
      authenticated: true,
      graphNdjson: await graphFixture(),
      dashboard: opsLibraryDashboard({
        graph: { ...graph, status: 'partial', nodeCount: 30, edgeCount: 20 },
        documentMetrics: {
          ...documentMetrics,
          total: 350,
          ready: 350,
          graphReady: 349,
          graphSparse: 1,
          failed: 0,
          processing: 0,
          queued: 0,
          readable: 350,
        },
      }),
    })
    const gap = page.getByRole('link', { name: 'Missing links: 1' })
    await expect(gap).toHaveAttribute('href', '/documents?status=graphgap')
    await gap.focus()
    await expect(page.getByRole('tooltip')).toContainText('graph covers 349 of 350 ready documents')
    await page.keyboard.press('Escape')
    await expect(gap).toBeFocused()
    const toolbar = page.getByRole('group', { name: 'Connection view tools' })
    const search = toolbar.getByRole('searchbox', { name: 'Search nodes' })
    const layout = toolbar.getByRole('group', { name: 'Layout' })
    const fit = toolbar.getByRole('button', { name: 'Fit graph' })
    await expect(search).toBeVisible()
    await expect(layout).toBeVisible()
    await expect(fit).toBeVisible()
    const searchBox = await search.boundingBox()
    const layoutBox = await layout.boundingBox()
    expect(searchBox!.width).toBeGreaterThan(180)
    if (width <= 820) expect(layoutBox!.y).toBeGreaterThan(searchBox!.y + searchBox!.height)
    else expect(Math.abs(layoutBox!.y - searchBox!.y)).toBeLessThan(10)
    const fitBox = await fit.boundingBox()
    expect(Math.abs(layoutBox!.y - fitBox!.y)).toBeLessThan(10)
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
    ).toBe(true)
    await search.fill('no-such-node')
    await expect(page.getByText('No matching nodes')).toBeVisible()
    await search.clear()
    await expect(page.getByText('No matching nodes')).toBeHidden()
    await expect(search).toBeFocused()
    await page.keyboard.press('Tab')
    const previous = layout.getByRole('button', { name: 'Previous layout' })
    await expect(previous).toBeFocused()
    await previous.press('Enter')
    await expect(layout).toContainText('Clusters')
    await previous.press('ArrowRight')
    const picker = layout.getByRole('button', { name: 'Layout: Force' })
    await picker.press('Enter')
    await expect(page.getByRole('menuitemradio')).toHaveCount(11)
    await page.getByRole('menuitemradio', { name: 'Hubs', exact: true }).click()
    await expect(layout.getByRole('button', { name: 'Layout: Hubs' })).toBeFocused()
    await layout.getByRole('button', { name: 'Next layout' }).click()
    await expect(layout).toContainText('Sources')
    await fit.click()
    if (width <= 820) {
      const filters = toolbar.getByRole('button', { name: 'Filters' })
      await filters.click()
      await expect(page.getByRole('dialog', { name: 'Filters' })).toBeVisible()
      await page.keyboard.press('Escape')
      await expect(filters).toBeFocused()
    }
    await page.screenshot({ path: `test-results/e2e/graph-controls-${width}.png` })
    if (width === 820) {
      await page.emulateMedia({ forcedColors: 'active' })
      await toolbar.getByRole('button', { name: 'Filters' }).press('Enter')
      const concept = page.getByRole('dialog').getByRole('button', { name: /^Concept \d/ })
      await concept.press('Space')
      await expect(concept).toHaveAttribute('aria-pressed', 'false')
      await expect(concept).toHaveCSS('outline-style', 'solid')
      await page.screenshot({ path: 'test-results/e2e/graph-filters-contrast.png' })
      await page.keyboard.press('Escape')
    }
    await gap.click()
    await expect(page).toHaveURL(/\/documents\?status=graphgap/)
    await issues.assertClean()
  })
}

for (const theme of ['light', 'dark'] as const) {
  for (const width of [1440, 320]) {
    test.describe(`Graph filters at ${width}px in ${theme}`, () => {
      const touch = width === 320
      test.use({ hasTouch: touch, viewport: { width, height: 800 }, reducedMotion: 'reduce' })

      test('keeps hidden types readable and isolates a subtype without modifier keys', async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page)
        const ru = theme === 'dark'
        await page.addInitScript(
          ({ theme, ru }) => {
            localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
            localStorage.setItem('ironrag.v1.locale', ru ? 'ru' : 'en')
          },
          { theme, ru },
        )
        await openMockedApp(page, '/graph', {
          authenticated: true,
          graphNdjson: await graphFixture(),
          dashboard: opsLibraryDashboard({
            graph: { ...opsLibraryDashboard().graph, nodeCount: 30, edgeCount: 20 },
          }),
        })
        await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
        const search = page.getByRole('searchbox', { name: ru ? 'Поиск узлов' : 'Search nodes' })
        const trigger = page.getByRole('button', { name: ru ? 'Фильтры' : 'Filters', exact: true })
        const legend = page.getByRole('complementary', {
          name: ru ? 'Типы сущностей' : 'Entity types',
        })
        const type = legend.getByRole('button', { name: ru ? /^Концепция \d/ : /^Concept \d/ })
        const other = legend.getByRole('button', { name: ru ? /^Артефакт / : /^Artifact / })
        const sub = legend.getByRole('button', { name: /^Configurationwithalongunbrokenname/ })
        await search.fill('Chosen node')
        if (touch) await trigger.tap()
        const more = legend.getByRole('button', { name: ru ? /^ещё \d/ : /^\+\d more/ })
        await more.press('Enter')
        await expect(legend.getByRole('button', { name: /^Group 7/ })).toBeVisible()
        const less = legend.getByRole('button', {
          name: ru ? 'Свернуть' : 'Show less',
          exact: true,
        })
        await expect(less).toBeFocused()
        await less.press('Space')
        await expect(more).toBeFocused()
        await other.click()
        await sub.click()
        await expect(other).toHaveAttribute('aria-pressed', 'false')
        await expect(sub).toHaveAttribute('aria-pressed', 'false')
        const empty = page.getByText(ru ? 'Узлы не найдены' : 'No matching nodes')
        await expect(empty).toBeVisible()
        await page.screenshot({ path: testInfo.outputPath('hidden.png') })
        for (const row of [other, sub]) {
          const colors = await row.evaluate((el) => {
            let opacity = 1
            let background = ''
            for (let node: Element | null = el; node; node = node.parentElement) {
              const style = getComputedStyle(node)
              opacity *= Number(style.opacity)
              if (!background && style.backgroundColor !== 'rgba(0, 0, 0, 0)')
                background = style.backgroundColor
            }
            return {
              background,
              opacity,
              text: getComputedStyle(el).color,
              count: getComputedStyle(el.querySelector('small')!).color,
            }
          })
          expect(colors.opacity).toBe(1)
          expect(contrast(colors.text, colors.background)).toBeGreaterThanOrEqual(4.5)
          expect(contrast(colors.count, colors.background)).toBeGreaterThanOrEqual(4.5)
        }
        if (touch) {
          await page.addStyleTag({ content: 'html { font-size: 200% }' })
          await expect(page.locator('html')).toHaveCSS('font-size', '32px')
        }
        const only = legend.getByRole('button', {
          name: ru ? 'Только: Концепция' : 'Only: Concept',
          exact: true,
        })
        const isolate = legend.getByRole('button', {
          name: /^(Only|Только): .*Configurationwithalongunbrokenname/,
        })
        if (touch) await isolate.tap()
        else {
          await sub.focus()
          await page.keyboard.press('Tab')
          await expect(isolate).toBeFocused()
          await page.keyboard.press('Enter')
        }
        await expect(isolate).toHaveAttribute('aria-pressed', 'true')
        await expect(empty).toBeHidden()
        await expect(sub).toHaveAttribute('aria-pressed', 'true')
        await expect(other).toHaveAttribute('aria-pressed', 'false')
        await expect(isolate).toBeInViewport({ ratio: 1 })
        await page.screenshot({ path: testInfo.outputPath('isolated.png') })
        const clipped = await legend.locator('button').evaluateAll((nodes) =>
          nodes
            .filter((el) => {
              const rect = el.getBoundingClientRect()
              const icon = el.querySelector('svg')
              const label = el.querySelector('.graph-legend__name')
              return (
                el.scrollWidth > el.clientWidth + 1 ||
                rect.right > window.innerWidth ||
                (icon &&
                  label &&
                  icon.getBoundingClientRect().right > label.getBoundingClientRect().left) ||
                (matchMedia('(pointer: coarse)').matches && (rect.height < 44 || rect.width < 44))
              )
            })
            .map((el) => el.textContent),
        )
        expect(clipped).toEqual([])
        await only.press('Space')
        await expect(only).toHaveAttribute('aria-pressed', 'true')
        await expect(isolate).toHaveAttribute('aria-pressed', 'false')
        await expect(type).toHaveAttribute('aria-pressed', 'true')
        const reset = legend.getByRole('button', { name: ru ? 'Сбросить' : 'Reset' })
        if (touch) await reset.tap()
        else await reset.press('Enter')
        await expect(other).toHaveAttribute('aria-pressed', 'true')
        await expect(type).toBeFocused()
        const last = legend.getByRole('button', {
          name: ru ? 'Только: Атрибут' : 'Only: Attribute',
          exact: true,
        })
        await last.press('Enter')
        await expect(last).toBeInViewport({ ratio: 1 })
        await last.press('Enter')
        await expect(last).toBeInViewport({ ratio: 1 })
        if (touch) {
          await page.keyboard.press('Escape')
          await expect(trigger).toBeFocused()
          await expect(trigger).toBeInViewport({ ratio: 1 })
          expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        }
        await expect(search).toHaveValue('Chosen node')
        await expect(empty).toBeHidden()
        await issues.assertClean()
      })
    })
  }
}

for (const theme of ['light', 'dark'] as const) {
  for (const width of [1440, 390]) {
    test(`uses readable semantic accents on a ${theme} dashboard at ${width}px`, async ({
      page,
    }) => {
      const issues = watchBrowserIssues(page)
      await page.setViewportSize({ width, height: width === 390 ? 844 : 1000 })
      await page.addInitScript((selectedTheme) => {
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(selectedTheme))
      }, theme)
      await openMockedApp(page, '/dashboard', { authenticated: true })
      await expect(page.locator('.dashboard-metrics')).toBeVisible()
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await expect(page.locator('.dashboard-distribution-track')).toHaveCount(2)
      await expect(
        page.locator('.dashboard-distribution-track [data-status="ready"]'),
      ).toBeVisible()
      await expect(
        page.locator('.dashboard-distribution-track [data-status="graphgap"]'),
      ).toBeVisible()

      const palette = await page.evaluate(() => {
        const styles = getComputedStyle(document.documentElement)
        const token = (name: string) => styles.getPropertyValue(`--${name}`).trim()
        const pairs: Array<readonly [string, string, number?]> = [
          ['text', 'surface'],
          ['muted', 'surface'],
          ['muted', 'surface-2'],
          ['muted', 'surface-3'],
          ['muted', 'accent-soft'],
          ['accent-foreground', 'accent'],
          ['accent-foreground', 'accent-hover'],
          ['accent', 'accent-soft'],
          ['control-border', 'surface', 3],
          ['control-border', 'surface-2', 3],
          ['control-border', 'surface-3', 3],
          ...['ready', 'processing', 'warning', 'failed', 'sparse'].map(
            (tone) => [tone, `${tone}-bg`] as const,
          ),
        ]
        return {
          accent: token('accent'),
          ready: token('ready'),
          processing: token('processing'),
          sparse: token('sparse'),
          pairs: pairs.map(([foreground, background, minimum = 4.5]) => ({
            name: `${foreground} on ${background}`,
            foreground: token(foreground),
            background: token(background),
            minimum,
          })),
          overflow: document.documentElement.scrollWidth > window.innerWidth,
        }
      })
      expect(
        new Set([palette.accent, palette.ready, palette.processing, palette.sparse]).size,
      ).toBe(4)
      for (const { name, foreground, background, minimum } of palette.pairs) {
        expect(contrast(foreground, background), name).toBeGreaterThanOrEqual(minimum)
      }
      expect(palette.overflow).toBe(false)
      await page.screenshot({ path: `test-results/e2e/dashboard-${theme}-${width}.png` })
      await issues.assertClean()
    })
  }
}

test('opens the library picker directly from the assistant and restores focus', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await openMockedApp(page, '/assistant', {
    authenticated: true,
    libraries: [catalogLibrary()],
    workspaces: [
      { id: 'empty', name: 'Empty', slug: 'empty' },
      { id: 'workspace-alpha', name: 'Alpha', slug: 'alpha' },
    ],
  })
  const main = page.getByRole('main')
  const picker = main.getByRole('button', { name: 'Choose a library' })
  await expect(main.getByRole('heading', { level: 1, name: 'Assistant' })).toBeVisible()
  await picker.press('Enter')
  const dialog = page.getByRole('dialog')
  await expect(dialog.getByRole('option', { name: 'Alpha' })).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(picker).toBeFocused()
  await expect(page).toHaveURL(/\/assistant\?/)
  await issues.assertClean()
})

test('explains how to get access without sending a reader to administration', async ({ page }) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await page.setViewportSize({ width: 320, height: 600 })
  await openMockedApp(page, '/documents', {
    authenticated: true,
    viewer: { ...shellViewerFixture, role: 'viewer', isAdmin: false, accessLabel: 'Viewer' },
    libraries: [],
  })
  const main = page.getByRole('main')
  await expect(main.getByText('Ask an administrator for access to a library.')).toBeVisible()
  await expect(main.getByRole('link')).toHaveCount(0)
  await expect(main.getByRole('button')).toHaveCount(0)
  await issues.assertClean()
})

for (const role of ['operator', 'viewer'] as const) {
  test(`keeps the restricted administration route understandable for ${role}`, async ({ page }) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width: 320, height: 844 })
    await openMockedApp(page, '/admin/system', {
      authenticated: true,
      viewer: { ...shellViewerFixture, role, isAdmin: false, accessLabel: role },
    })
    const main = page.getByRole('main')
    await expect(main.getByText('This section is for administrators')).toBeVisible()
    await expect(main.getByRole('link', { name: 'Dashboard' })).toHaveAttribute(
      'href',
      '/dashboard',
    )
    await expect(main.locator('.mcp-guide')).toHaveCount(0)
    await issues.assertClean()
  })
}

for (const width of [1440, 320]) {
  const theme = width === 320 ? 'dark' : 'light'
  test.describe(`guest at ${width}px`, () => {
    test.beforeEach(async ({ page }) => {
      await page.setViewportSize({ width, height: 900 })
      await page.addInitScript((theme) => {
        localStorage.setItem('ironrag.v1.locale', 'en')
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      }, theme)
    })
    test('keeps sign-in errors and keyboard focus together', async ({ page }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      await openMockedApp(page, '/login', { authenticated: false })
      const login = page.getByRole('textbox', { name: 'Login' })
      await expect(login).toBeFocused()
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      await page.keyboard.press('Tab')
      await expect(page.getByLabel('Password')).toBeFocused()
      await page.keyboard.press('Enter')
      await expect(page.getByRole('alert')).toHaveText('Enter your login and password.')
      await expect(login).toBeFocused()
      await page.screenshot({ path: testInfo.outputPath('login.png') })
      await page.getByRole('button', { name: 'Change language' }).click()
      await expect(page.getByRole('textbox', { name: 'Логин' })).toBeVisible()
      await issues.assertClean()
    })
    test('keeps provider setup fields reachable', async ({ page }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      await openMockedApp(page, '/login', {
        authenticated: false,
        bootstrapRequired: true,
      })
      const provider = page.getByRole('combobox', { name: 'Provider' })
      await expect(provider).toHaveText('Hosted Router')
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      if (width === 320) await page.addStyleTag({ content: 'html {font-size:200% !important}' })
      await chooseOption(provider, 'Local Runtime')
      await expectSelectToFit(provider)
      const url = page.getByRole('textbox', { name: 'Provider address' })
      await url.focus()
      await page.keyboard.press('Tab')
      await expect(url).toHaveAttribute('aria-invalid', 'true')
      await expect(page.getByRole('button', { name: 'Complete Setup' })).toBeDisabled()
      await page.screenshot({ path: testInfo.outputPath('setup.png'), fullPage: true })
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
        width,
      )
      await issues.assertClean()
    })
  })
}

for (const width of [1440, 320]) {
  test(`keeps one primary action per empty list at ${width}px`, async ({ page }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: 844 })
    await page.addInitScript(
      (theme) => {
        localStorage.setItem('ironrag.v1.locale', 'ru')
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      },
      width === 1440 ? 'dark' : 'light',
    )
    const config = {
      authenticated: true,
      libraries: [catalogLibrary()],
      documents: {
        items: [],
        document: { id: 'doc-1', fileName: 'doc.txt', body: '' },
        revisions: [],
      },
    }
    const checkAction = async (label: string, empty: string, name: string) => {
      await expect(page.getByText(empty, { exact: true })).toBeVisible()
      const action = page.getByRole('button', { name: label, exact: true })
      await expect(action).toBeInViewport()
      await expect(page.locator('.state-card').getByRole('button')).toHaveCount(0)
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      await page.screenshot({ path: testInfo.outputPath(`${name}-${width}.png`) })
      return action
    }
    const checkForm = async (label: string, empty: string, name: string) => {
      const action = await checkAction(label, empty, name)
      if (width === 320) {
        await page.setViewportSize({ width, height: 600 })
        await page.addStyleTag({ content: 'html { font-size: 200% }' })
      }
      await action.click()
      const dialog = page.getByRole('dialog', { name: label })
      const input = dialog.getByRole('textbox').first()
      await expect(input).toBeVisible()
      await input.focus()
      await expect(input).toBeInViewport({ ratio: 1 })
      await page.screenshot({ path: testInfo.outputPath(`${name}-form-${width}.png`) })
      await page.keyboard.press('Escape')
      await expect(action).toBeFocused()
    }

    await openMockedApp(page, '/documents', config)
    const upload = await checkAction('Загрузить документы', 'Документов пока нет', 'documents')
    const [picker] = await Promise.all([page.waitForEvent('filechooser'), upload.press('Enter')])
    expect(picker.isMultiple()).toBe(true)
    await picker.setFiles([])
    await page.getByRole('tab', { name: 'Веб-загрузка' }).click()
    await checkForm('Добавить ссылку', 'Веб-загрузок пока нет', 'web')

    await openMockedApp(page, '/admin/webhooks', config)
    await checkForm('Создать вебхук', 'Вебхуков пока нет', 'webhooks')
    await issues.assertClean()
  })

  test(`shares accessible tabs across Documents and AI settings at ${width}px`, async ({
    page,
  }) => {
    const issues = watchBrowserIssues(page)
    await page.setViewportSize({ width, height: 844 })
    if (width === 320) {
      await page.addInitScript(() => {
        localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
      })
    }
    const items = documentGridItems()
    const config = {
      authenticated: true,
      ai: { providers: [], models: [], accounts: [], bindings: [] },
      documents: {
        items,
        document: { id: items[0]!.id, fileName: items[0]!.fileName, body: 'grid fixture' },
        revisions: [],
      },
    }
    await openMockedApp(page, '/documents', config)
    const documents = page.getByRole('tab', { name: 'List', exact: true })
    await expect(documents).toBeVisible()
    await documents.focus()
    await page.keyboard.press('ArrowRight')
    const webImport = page.getByRole('tab', { name: 'Web Ingest', exact: true })
    await expect(webImport).toBeFocused()
    await expect(webImport.getByText('0', { exact: true })).toHaveCount(0)
    await expect(webImport).toHaveAttribute('aria-selected', 'true')
    await expect(page.getByRole('tabpanel', { name: 'Web Ingest', exact: true })).toBeVisible()
    await page.keyboard.press('Home')
    await expect(documents).toBeFocused()
    await expect(page.getByRole('tabpanel', { name: 'List', exact: true })).toBeVisible()
    await page.screenshot({ path: `test-results/e2e/documents-tabs-${width}.png` })

    await openLibraryBindings(page, config)
    const bindings = page.getByRole('tab', { name: 'Bindings', exact: true })
    await expect(bindings).toBeVisible()
    await bindings.focus()
    await page.keyboard.press('ArrowRight')
    const accounts = page.getByRole('tab', { name: 'Accounts', exact: true })
    await expect(accounts).toBeFocused()
    await expect(page).toHaveURL(/[?&]section=accounts(?:&|$)/)
    await expect(page.getByRole('tabpanel', { name: 'Accounts', exact: true })).toBeVisible()
    await page.keyboard.press('End')
    const catalog = page.getByRole('tab', { name: 'Catalog', exact: true })
    await expect(catalog).toBeFocused()
    await expect(page).toHaveURL(/[?&]section=catalog(?:&|$)/)
    await expect(page.getByRole('tabpanel', { name: 'Catalog', exact: true })).toBeVisible()
    const models = page.getByRole('tab', { name: 'Models', exact: true })
    const providers = page.getByRole('tab', { name: 'Providers', exact: true })
    await providers.click()
    await expect(page).toHaveURL(/[?&]catalog=providers(?:&|$)/)
    await models.click()
    await expect(page).not.toHaveURL(/[?&]catalog=/)
    await page.goBack()
    await expect(providers).toHaveAttribute('aria-selected', 'true')
    await page.goForward()
    await expect(models).toHaveAttribute('aria-selected', 'true')
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth > window.innerWidth,
    )
    expect(overflow).toBe(false)
    await page.screenshot({ path: `test-results/e2e/ai-catalog-tabs-${width}.png` })
    await issues.assertClean()
  })
}

test.describe('web ingest', () => {
  test.use({ hasTouch: true, reducedMotion: 'reduce' })

  function completedRun() {
    const sample = opsLibraryDashboard().recentWebRuns[0]!
    return {
      ...sample,
      runState: 'completed',
      mode: 'recursive_crawl',
      counts: {
        ...sample.counts,
        discovered: 2,
        eligible: 1,
        duplicates: 0,
        processed: 1,
        processing: 0,
      },
      normalizedSeedUrl: sample.seedUrl,
      workspaceId: 'workspace-alpha',
      mutationId: 'web-import',
      requestedAt: sample.lastActivityAt!,
    }
  }

  for (const [locale, theme, width] of [
    ['ru', 'light', 1440],
    ['ru', 'dark', 320],
    ['en', 'light', 320],
    ['en', 'dark', 1000],
  ] as const) {
    test(`reviews link settings without writing at ${width}px in ${locale} ${theme}`, async ({
      page,
    }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      const run = completedRun()
      await page.setViewportSize({ width, height: 900 })
      await page.addInitScript(
        ({ locale, theme }) => {
          localStorage.setItem('ironrag.v1.locale', locale)
          localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
        },
        { locale, theme },
      )
      await openMockedApp(page, '/documents', {
        authenticated: true,
        libraries: [catalogLibrary()],
        webIngest: { run, pages: [] },
      })
      await page.getByRole('tab', { name: /Веб-загрузка|Web Ingest/ }).click()
      const reuse = page.getByRole('button', { name: /Повторить настройки|Reuse settings/ })
      await reuse.click()
      const dialog = page.getByRole('dialog')
      const seed = dialog.getByRole('textbox', { name: /Адрес страницы|Page URL/ })
      const depth = dialog.getByRole('spinbutton', { name: /Глубина|Max depth/ })
      await expect(seed).toHaveValue(run.seedUrl)
      await expect(depth).toHaveValue(String(run.maxDepth))
      await expect(dialog.getByText(/Обход: разрешено 1|Crawl: allow 1/)).toBeVisible()
      await expect(dialog.getByText(/правила сохранятся|saves these rules/)).toBeVisible()
      await page.keyboard.press('Escape')
      await expect(reuse).toBeFocused()
      const add = page.getByRole('button', { name: /Добавить ссылку|Add link/ })
      await add.tap()
      await expect(seed).toHaveValue('')
      await expect(seed).toBeFocused()
      await expect(depth).toHaveValue('3')
      await page.evaluate(() => document.fonts.ready)
      const checkLayout = async (state: string) => {
        expect(
          await dialog.evaluate((el) =>
            [el, ...el.querySelectorAll('.dialog-body, form, details, fieldset')].every(
              (e) => e.scrollWidth <= e.clientWidth + 1,
            ),
          ),
        ).toBe(true)
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        await page.screenshot({ path: testInfo.outputPath(`${state}.png`) })
      }
      await checkLayout('initial')
      const increase = dialog.getByRole('button', {
        name: /Глубина: увеличить|Max depth: increase/,
      })
      const decrease = dialog.getByRole('button', {
        name: /Глубина: уменьшить|Max depth: decrease/,
      })
      for (const step of [increase, decrease]) {
        const bounds = await step.boundingBox()
        expect(bounds!.width).toBeGreaterThanOrEqual(44)
        expect(bounds!.height).toBeGreaterThanOrEqual(44)
      }
      await increase.tap()
      await expect(depth).toHaveValue('4')
      await decrease.tap()
      await expect(depth).toHaveValue('3')
      const start = dialog.getByRole('button', { name: /Начать загрузку|Start import/ })
      await start.tap()
      await expect(seed).toBeFocused()
      await expect(seed).toHaveAttribute('aria-invalid', 'true')
      await seed.fill('docs.example.org')
      const mode = dialog.getByRole('combobox', { name: /Режим|Mode/ })
      await chooseOption(mode, locale === 'ru' ? 'Одна страница' : 'Single page')
      await expect(dialog.getByRole('spinbutton')).toHaveCount(0)
      await expect(dialog.getByRole('combobox')).toHaveCount(1)
      await checkLayout('single')
      if (width === 320)
        await page.evaluate(() => {
          document.documentElement.style.fontSize = '200%'
        })
      await chooseOption(mode, locale === 'ru' ? 'По ссылкам' : 'Follow links')
      const boundary = dialog.getByRole('combobox', { name: /Границы обхода|Crawl boundary/ })
      await boundary.press('Enter')
      await expect(page.getByRole('option')).toHaveCount(3)
      await page.keyboard.press('Escape')
      await expect(boundary).toBeFocused()
      await expect(dialog).toBeVisible()
      await chooseOption(boundary, locale === 'ru' ? 'С поддоменами' : 'Subdomains')
      const pages = dialog.getByRole('spinbutton', { name: /Максимум страниц|Max pages/ })
      await pages.fill('10000')
      await expect(
        dialog.getByRole('button', { name: /Максимум страниц: увеличить|Max pages: increase/ }),
      ).toBeDisabled()
      await pages.scrollIntoViewIfNeeded()
      await checkLayout('max-pages')
      const metrics = await pages.evaluate((field: HTMLInputElement) => {
        const style = getComputedStyle(field)
        const context = document.createElement('canvas').getContext('2d')!
        context.font = `${style.fontSize} ${style.fontFamily}`
        const available =
          field.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
        return { width: context.measureText(field.value).width, available }
      })
      expect(metrics.width).toBeLessThanOrEqual(metrics.available)
      await expectSelectToFit(mode)
      await expectSelectToFit(boundary)
      const rules = dialog.locator('summary')
      await rules.tap()
      const block = dialog.getByRole('textbox', { name: /Исключить URL|Exclude URLs/ }).last()
      await block.fill('path_prefix:docs')
      await rules.tap()
      await start.tap()
      await expect(block).toBeFocused()
      await expect(block).toHaveAccessibleDescription(/Строка 1|Line 1/)
      await expect(block).toBeInViewport()
      await checkLayout('error')
      await block.fill('/drafts')
      const preview = dialog.getByRole('textbox', { name: /Проверка URL|URL check/ })
      await preview.fill('docs.example.org/drafts')
      await preview.press('Enter')
      await dialog.getByText(/Заблокировано|Blocked/, { exact: true }).scrollIntoViewIfNeeded()
      await checkLayout('preview')
      await dialog.getByRole('button', { name: /Отменить|Cancel/ }).tap()
      await expect(add).toBeFocused()
      await issues.assertClean()
    })
  }

  test('combines status with a translated reason without clipping controls', async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    const requests: string[] = []
    page.on('request', (request) => {
      const path = new URL(request.url()).pathname
      if (path.startsWith('/v1/content/web-runs')) requests.push(path)
    })
    const run = completedRun()
    const start = {
      candidateId: 'start',
      candidateState: 'processed',
      depth: 0,
      discoveredAt: run.requestedAt,
      hostClassification: 'same_host',
      normalizedUrl: run.seedUrl,
      runId: run.runId,
      updatedAt: run.requestedAt,
    }
    const skipped = {
      ...start,
      candidateId: 'private',
      candidateState: 'excluded',
      classificationReason: 'url_filter' as const,
      depth: 1,
      normalizedUrl: `${run.seedUrl}/guide/private`,
    }
    await page.addInitScript(() => localStorage.setItem('ironrag.v1.locale', 'ru'))
    await openMockedApp(page, '/documents', {
      authenticated: true,
      webIngest: { run, pages: [start, skipped] },
    })
    const tab = page.getByRole('tab', { name: 'Веб-загрузка', exact: true })
    await expect(tab).toBeVisible()
    expect(requests).toEqual([])
    await tab.click()
    await page.getByRole('button', { name: /docs\.example\.test/ }).click()
    await expect(page.getByRole('progressbar')).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Отменить запуск' })).toHaveCount(0)
    const status = page.getByRole('combobox', { name: 'Статус страницы' })
    const search = page.getByRole('searchbox', { name: 'URL, тип или причина' })
    await expect(search).toBeVisible()
    expect(requests).toEqual(['/v1/content/web-runs', `/v1/content/web-runs/${run.runId}/pages`])
    await expect(page.getByRole('link', { name: 'Открыть начальную страницу' })).toHaveAttribute(
      'href',
      run.seedUrl,
    )
    await expect(page.getByRole('link', { name: skipped.normalizedUrl })).toHaveAttribute(
      'href',
      skipped.normalizedUrl,
    )
    for (const [width, colorScheme] of [
      [1280, 'light'],
      [1280, 'dark'],
      [320, 'light'],
      [320, 'dark'],
    ] as const) {
      await page.setViewportSize({ width, height: 900 })
      await page.emulateMedia({ colorScheme })
      await expect(page.locator('html')).toHaveAttribute('data-theme', colorScheme)
      await page.evaluate(() => document.fonts.ready)
      await expectSelectToFit(status)
      const colors = await search.evaluate((el) => ({
        hint: getComputedStyle(el, '::placeholder').color,
        background: getComputedStyle(el).backgroundColor,
        border: getComputedStyle(el).borderColor,
      }))
      expect(contrast(colors.hint, colors.background)).toBeGreaterThanOrEqual(4.5)
      expect(contrast(colors.border, colors.background)).toBeGreaterThanOrEqual(3)
      await page.screenshot({ path: testInfo.outputPath(`web-${width}-${colorScheme}.png`) })
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
      for (const control of [search, status]) {
        const box = await control.boundingBox()
        expect(box!.height).toBeGreaterThanOrEqual(44)
        expect(box!.x + box!.width).toBeLessThanOrEqual(width)
      }
    }
    await search.fill('исключено')
    await expect(page.getByText(skipped.normalizedUrl)).toBeVisible()
    await page.keyboard.press('Tab')
    await expect(status).toBeFocused()
    await chooseOption(status, 'Обработано')
    await expect(page.getByText('Страницы не найдены')).toBeVisible()
    await search.clear()
    await expect(page.getByText(skipped.normalizedUrl)).toBeHidden()
    await chooseOption(status, 'Все статусы')
    await expect(page.getByText(skipped.normalizedUrl)).toBeVisible()
    await issues.assertClean()
  })
})

test('renders the compact neutral shell without removing navigation or scope controls', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page)
  await page.setViewportSize({ width: 1440, height: 1000 })
  await openMockedApp(page, '/dashboard', { authenticated: true })
  await expect(page.locator('.dashboard-metrics')).toBeVisible()

  for (const route of ['/dashboard', '/documents', '/graph', '/assistant']) {
    await expect(page.locator(`.sidebar a[href="${route}"]`)).toBeVisible()
  }
  await expect(page.locator('.context-switcher')).toBeVisible()
  await expect(page.getByRole('heading', { level: 1 })).toHaveCount(1)
  const dimensions = await page.evaluate(() => ({
    sidebar: document.querySelector('.sidebar')?.getBoundingClientRect().width,
    topbar: document.querySelector('.topbar')?.getBoundingClientRect().height,
    background: getComputedStyle(document.body).backgroundColor,
  }))
  expect(dimensions.sidebar).toBe(224)
  expect(dimensions.topbar).toBe(48)
  expect(dimensions.background).toBe('rgb(250, 250, 250)')
  await issues.assertClean()
})

test('keeps shell search and account preferences usable without clipping', async ({
  page,
}, testInfo) => {
  const issues = watchBrowserIssues(page)
  await page.emulateMedia({ colorScheme: 'light' })
  await page.setViewportSize({ width: 1440, height: 900 })
  await openMockedApp(page, '/dashboard', { authenticated: true })

  const actions = page.getByRole('group', { name: 'App actions' })
  const search = actions.getByRole('button', { name: /Search or jump to/ })
  const account = actions.getByRole('button', { name: 'User menu' })
  const searchDialog = page.getByRole('dialog', { name: 'Search' })
  await expect(actions.getByRole('button')).toHaveCount(2)
  await expect(search.getByText('Search', { exact: true })).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('shell-header-desktop.png') })

  await account.focus()
  await page.keyboard.press('ArrowDown')
  const menu = page.getByRole('menu')
  const system = menu.getByRole('menuitemradio', { name: 'System' })
  const dark = menu.getByRole('menuitemradio', { name: 'Dark' })
  await expect(system).toBeChecked()
  await expect(system).toBeFocused()
  await page.keyboard.press('Control+k')
  await expect(searchDialog).toBeHidden()
  await expect(system).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(menu.getByRole('menuitemradio', { name: 'Light' })).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(dark).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  await expect(account).toBeFocused()

  for (const width of [900, 320]) {
    await page.setViewportSize({ width, height: 812 })
    await expect(search).toBeVisible()
    await expect(account).toBeVisible()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
      width,
    )
  }
  await expect(search.getByText('Search', { exact: true })).toBeHidden()
  await search.click()
  await expect(searchDialog).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(search).toBeFocused()

  await page.addStyleTag({ content: 'html { font-size: 200%; }' })
  const geometry = await page.locator('.topbar').evaluate((header) => {
    const bounds = header.getBoundingClientRect()
    const buttons = [...header.querySelectorAll('button')]
      .map((button) => button.getBoundingClientRect())
      .filter((rect) => rect.width > 0)
    return {
      fits: buttons.every(
        (rect) =>
          rect.left >= bounds.left &&
          rect.right <= bounds.right &&
          rect.top >= bounds.top &&
          rect.bottom <= bounds.bottom,
      ),
      separates: buttons.every((rect, index) => !index || buttons[index - 1]!.right <= rect.left),
    }
  })
  expect(geometry).toEqual({ fits: true, separates: true })

  await account.click()
  await expect(dark).toBeChecked()
  await expect(menu.getByRole('menuitemradio', { name: 'English' })).toBeChecked()
  await page.screenshot({ path: testInfo.outputPath('shell-header-mobile-dark.png') })
  await menu.getByRole('menuitemradio', { name: 'Русский' }).click()
  const russianSearch = page.getByRole('button', { name: /Поиск и быстрый переход/ })
  await expect(russianSearch).toBeVisible()
  await page.reload()
  await expect(russianSearch).toBeVisible()
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  await issues.assertClean()
})

for (const { width, theme } of [
  { width: 1440, theme: 'light' },
  { width: 320, theme: 'dark' },
] as const) {
  test(`keeps the scope picker usable at ${width}px in the ${theme} theme`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page)
    const workspaceId = 'scope-research'
    await page.emulateMedia({ colorScheme: theme })
    await page.setViewportSize({ width, height: 812 })
    await openMockedApp(page, '/dashboard', {
      authenticated: true,
      workspaces: [{ id: workspaceId, name: 'Research workspace', slug: workspaceId }],
      libraries: Array.from({ length: 21 }, (_, index) => ({
        id: `scope-library-${index + 1}`,
        slug: `scope-library-${index + 1}`,
        displayName: `Research library ${index + 1}`,
        workspaceId,
        description: null,
        extractionPrompt: null,
        lifecycleState: 'active',
        includeDocumentHintInMcpAnswers: false,
        ingestionReadiness: { ready: true, missingBindingPurposes: [] },
        runtimeReadiness: { missingBindingPurposes: [] },
        recognitionPolicy: { rasterImageEngine: 'vision' },
        retrievalConfig: { lexical: { textSearchConfig: 'english' } },
        webIngestPolicy: {
          crawlFilter: { allowPatterns: [], blockPatterns: [] },
          materializationFilter: { allowPatterns: [], blockPatterns: [] },
        },
      })),
    })

    const trigger = page.getByRole('button', { name: /Research workspace/ })
    const dialog = page.getByRole('dialog', { name: 'Switch workspace & library' })
    const workspaceSearch = dialog.getByRole('searchbox', { name: 'Search workspaces' })
    const librarySearch = dialog.getByRole('searchbox', { name: 'Search libraries' })
    await trigger.press('Enter')
    await expect(dialog.getByText('Showing 20 of 21')).toBeVisible()
    const workspaceBox = await workspaceSearch.boundingBox()
    const libraryBox = await librarySearch.boundingBox()
    expect(workspaceBox).not.toBeNull()
    expect(libraryBox).not.toBeNull()
    if (width === 320) {
      expect(libraryBox!.y).toBeGreaterThan(workspaceBox!.y + workspaceBox!.height)
    } else {
      expect(libraryBox!.x).toBeGreaterThan(workspaceBox!.x + workspaceBox!.width)
    }

    await dialog.getByRole('button', { name: 'Show more' }).click()
    await expect(dialog.getByRole('option', { name: 'Research library 21' })).toBeVisible()
    await expect(dialog.getByText(/Showing \d+ of \d+/)).toHaveCount(0)
    await librarySearch.fill('not a library')
    await expect(dialog.getByText('No matches', { exact: true })).toBeVisible()
    await librarySearch.fill('Research library 21')
    const target = dialog.getByRole('option', { name: 'Research library 21', exact: true })
    await expect(target).toBeVisible()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
      width,
    )
    await dialog.screenshot({ path: testInfo.outputPath('scope-picker.png') })
    if (width === 320) {
      await page.addStyleTag({ content: 'html { font-size: 200%; }' })
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
        width,
      )
      await expect(target).toBeVisible()
    }
    await page.keyboard.press('Escape')
    await expect(dialog).toBeHidden()
    await expect(trigger).toBeFocused()

    await trigger.press('Enter')
    await expect(librarySearch).toHaveValue('')
    await librarySearch.fill('Research library 21')
    await expect(target).toBeVisible()
    await librarySearch.press('Tab')
    await expect(target).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(dialog).toBeHidden()
    await expect(
      page.getByRole('button', { name: /Research workspace.*Research library 21/ }),
    ).toBeVisible()
    await issues.assertClean()
  })
}

test('keeps primary actions legible in the dark theme', async ({ page }) => {
  const issues = watchBrowserIssues(page)
  await page.addInitScript(() => {
    localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
  })
  await openMockedApp(page, '/dashboard', { authenticated: true })
  await expect(page.locator('.dashboard-metrics')).toBeVisible()
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark')
  const action = page.locator('.page-header [data-slot="button"][data-variant="default"]').first()
  await expect(action).toBeVisible()
  const colors = await action.evaluate((element) => ({
    foreground: getComputedStyle(element).color,
    background: getComputedStyle(element).backgroundColor,
  }))
  expect(colors.foreground).toBe('rgb(19, 32, 58)')
  expect(colors.background).toBe('rgb(143, 178, 255)')
  await issues.assertClean()
})

test('keeps the narrow layout within its viewport and all routes reachable in the drawer', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page)
  await page.setViewportSize({ width: 390, height: 844 })
  await openMockedApp(page, '/dashboard', { authenticated: true })
  await expect(page.locator('.dashboard-metrics')).toBeVisible()
  await expect(page.locator('.sidebar')).toBeHidden()
  await page.locator('.topbar .mobile-menu').click()
  const menu = page.getByRole('dialog', { name: /Menu|Меню/u })
  await expect(menu).toBeVisible()
  for (const route of ['/dashboard', '/documents', '/graph', '/assistant']) {
    await expect(menu.locator(`a[href="${route}"]`)).toBeVisible()
  }
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390)

  await page.setViewportSize({ width: 1440, height: 1000 })
  await expect(menu).toHaveCount(0)
  await expect(page.locator('.sidebar a[href="/documents"]')).toBeVisible()
  await expect(page.locator('body')).not.toHaveCSS('pointer-events', 'none')
  await issues.assertClean()
})

for (const [width, locale, theme, title, action, cancel, description] of [
  [
    1440,
    'en',
    'light',
    'Delete user',
    'Delete',
    'Cancel',
    'reader will lose all permissions and all active sessions will end.',
  ],
  [
    390,
    'ru',
    'dark',
    'Удалить пользователя',
    'Удалить',
    'Отменить',
    'reader потеряет все права доступа. Активные сеансы завершатся.',
  ],
] as const) {
  test(`confirms deletion of the selected user without an unrelated warning at ${width}px`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: 844 })
    await page.addInitScript(
      ({ locale, theme }) => {
        localStorage.setItem('ironrag.v1.locale', locale)
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      },
      { locale, theme },
    )
    await openMockedApp(page, '/admin/users', {
      authenticated: true,
      users: [
        {
          authProviderKind: 'local',
          displayName: 'Example Reader',
          email: 'reader@example.test',
          login: 'reader',
          principalId: 'example-reader',
          role: 'viewer',
        },
      ],
    })
    const trigger = page
      .getByRole('article')
      .getByRole('button', { name: `${action}: reader`, exact: true })
    await trigger.press('Enter')

    const dialog = page.getByRole('dialog', { name: title, exact: true })
    await expect(dialog).toHaveAccessibleDescription(description)
    await expect(dialog.getByRole('button', { name: cancel })).toBeFocused()
    await expect(dialog).not.toContainText(/final administrator|последнего администратора/i)
    await expect(dialog.getByRole('button', { name: action, exact: true })).toBeEnabled()
    const box = await dialog.boundingBox()
    expect(box!.x).toBeGreaterThanOrEqual(0)
    expect(box!.x + box!.width).toBeLessThanOrEqual(width)
    await dialog.screenshot({ path: testInfo.outputPath(`delete-user-${width}.png`) })

    if (width === 390) await page.keyboard.press('Escape')
    else await dialog.getByRole('button', { name: cancel }).press('Enter')
    await expect(dialog).toHaveCount(0)
    await expect(trigger).toBeFocused()
    await issues.assertClean()
  })
}
