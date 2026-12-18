import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import { GRAPH_EDGE_RENDER_CAP } from '../src/features/graph/model/config'
import { watchBrowserIssues } from '../tests/e2e/mock-app'
import { firstGraphFrame, graphCounts } from './graph'
import { configureScope, openLibraryPage } from './scope'

const workspaceId = process.env.QA_WORKSPACE_ID?.trim()
const libraryId = process.env.QA_LIBRARY_ID?.trim()

if (Boolean(workspaceId) !== Boolean(libraryId)) {
  throw new Error('QA_WORKSPACE_ID and QA_LIBRARY_ID must be configured together')
}

type Scenario = {
  name: string
  path: string
  ready: (page: Page) => Promise<void>
  requiresConfiguredLibraryRequest?: boolean
}

const heading = (page: Page, name: RegExp) =>
  expect(page.getByRole('heading', { level: 1, name })).toBeVisible()

async function expectAuthenticatedPage(page: Page) {
  await expect(page.getByRole('heading', { name: /Вход|Login/i })).toHaveCount(0)
}

async function expectLiveDistributions(page: Page) {
  const distributions = page.locator(
    '.coverage-panel .dashboard-distribution-trigger, .coverage-panel .dashboard-distribution-empty',
  )
  await expect(distributions).toHaveCount(2)
  await expect(distributions.nth(0).locator('strong')).toHaveText(/Answer-ready|К ответам/i)
  await expect(distributions.nth(1).locator('strong')).toHaveText(/Graph-ready|К графу/i)
  for (const distribution of await distributions.all()) {
    await expect(distribution).toBeVisible()
    await expect(distribution.locator('strong')).not.toBeEmpty()
    if (await distribution.evaluate((element) => element.tagName === 'BUTTON')) {
      const segments = distribution.locator(
        '.dashboard-distribution-track .dashboard-distribution-segment',
      )
      expect(await segments.count()).toBeGreaterThan(0)
      const widths = await segments.evaluateAll((elements) =>
        elements.map((element) => Number.parseFloat((element as HTMLElement).style.width)),
      )
      expect(widths.every((width) => width > 0 && width <= 100)).toBe(true)
      expect(widths.reduce((sum, width) => sum + width, 0)).toBeCloseTo(100, 3)
      await distribution.click()
      await expect(page.locator('.dashboard-distribution-details:visible li')).toHaveCount(
        widths.length,
      )
      await distribution.click()
    }
  }
}

async function expectNoErrorState(page: Page) {
  await expect(page.locator('.state-card--error')).toHaveCount(0)
  await expect(page.getByText(/failed to render|не удалось отрисовать/i)).toHaveCount(0)
}

const scenarios: Scenario[] = [
  {
    name: 'dashboard',
    path: '/dashboard',
    requiresConfiguredLibraryRequest: true,
    ready: async (page) => {
      await expect(page.locator('.page-header .eyebrow')).toHaveText(/^Dashboard$|^Дашборд$/i)
      await expect(page.locator('.dashboard-skeleton')).toHaveCount(0, { timeout: 30_000 })
      if (libraryId) {
        await expect(page.locator('.dashboard-metrics')).toBeVisible()
        await expect(page.locator('.coverage-panel')).toBeVisible()
        await expectLiveDistributions(page)
      } else {
        await expect(
          page.locator('.dashboard-metrics, .state-card:not(.state-card--error)').first(),
        ).toBeVisible()
      }
    },
  },
  {
    name: 'documents',
    path: '/documents',
    requiresConfiguredLibraryRequest: true,
    ready: async (page) => {
      await heading(page, /Documents|Документы/i)
      await expect(page.getByText(/Loading documents|Загрузка документов/i)).toHaveCount(0, {
        timeout: 30_000,
      })
      if (libraryId) {
        await expect(page.getByRole('searchbox')).toBeVisible()
        await expect(
          page.getByRole('table').locator('tbody [data-slot="row-opener"]').first(),
        ).toBeVisible()
      } else {
        await expect(
          page.locator('.documents-page .data-grid, .state-card:not(.state-card--error)').first(),
        ).toBeVisible()
      }
    },
  },
  {
    name: 'graph',
    path: '/graph',
    requiresConfiguredLibraryRequest: true,
    ready: async (page) => {
      await heading(page, /Graph|Граф/i)
      await expect(page.locator('.graph-loading')).toHaveCount(0, { timeout: 120_000 })
      if (libraryId) {
        await expect(page.locator('.graph-workbench')).toBeVisible({ timeout: 120_000 })
        await firstGraphFrame(page, 120_000)
      } else {
        await expect(
          page
            .locator('.graph-workbench, .graph-page > .state-card:not(.state-card--error)')
            .first(),
        ).toBeVisible({ timeout: 120_000 })
      }
    },
  },
  {
    name: 'assistant',
    path: '/assistant',
    requiresConfiguredLibraryRequest: true,
    ready: async (page) => {
      await expect(page.locator('.assistant-layout .chat-surface')).toBeVisible()
      await expect(page.locator('.chat-surface .composer textarea')).toBeVisible()
      await expect(
        page.locator('.session-rail .session-group').filter({ hasText: /Loading|Загрузка/i }),
      ).toHaveCount(0, { timeout: 30_000 })
    },
  },
  {
    name: 'admin-libraries',
    path: '/admin/libraries',
    ready: async (page) => {
      await heading(page, /Libraries|Библиотеки/i)
      await expect(page.locator('.admin-metrics')).toBeVisible({ timeout: 30_000 })
      await expect(page.getByRole('table', { name: /Libraries|Библиотеки/i })).toBeVisible()
    },
  },
  {
    name: 'admin-queue',
    path: '/admin/queue',
    requiresConfiguredLibraryRequest: true,
    ready: async (page) => {
      await heading(page, /Processing queue|Очередь обработки/i)
      await expect(
        page.getByRole('region', { name: /Processing queue|Очередь обработки/i }),
      ).toHaveAttribute('aria-busy', 'false')
      await expect(page.locator('.queue-polling-indicator')).toHaveCount(0)
    },
  },
  {
    name: 'admin-ai-bindings',
    path: '/admin/ai?scope=library&section=bindings',
    requiresConfiguredLibraryRequest: true,
    ready: async (page) => {
      await heading(page, /Models and providers|Модели и провайдеры/i)
      await expect(page).toHaveURL(/[?&]section=bindings(?:&|$)/)
      await expect(page.locator('.settings-list > .settings-row').first()).toBeVisible()
    },
  },
  {
    name: 'admin-ai-accounts',
    path: '/admin/ai?scope=library&section=accounts',
    requiresConfiguredLibraryRequest: true,
    ready: async (page) => {
      await heading(page, /Models and providers|Модели и провайдеры/i)
      await expect(page).toHaveURL(/[?&]section=accounts(?:&|$)/)
      await expect(
        page.getByRole('heading', { level: 2, name: /Accounts in this scope|Учётные записи/i }),
      ).toBeVisible()
      // Stage bootstrap creates an instance account. It must remain visible as
      // inherited configuration while a library scope is selected.
      await expect(page.locator('.settings-list > .settings-row').first()).toBeVisible()
      const inheritedAccount = page
        .locator('.settings-list > .settings-row')
        .filter({ hasText: /Read-only|Только просмотр/i })
        .first()
      await expect(inheritedAccount).toBeVisible()
      await expect(inheritedAccount.getByRole('button')).toHaveCount(1)
      await expect(inheritedAccount.getByRole('button')).toHaveAttribute('aria-expanded', 'false')
    },
  },
  {
    name: 'admin-ai-catalog',
    path: '/admin/ai?scope=library&section=catalog',
    requiresConfiguredLibraryRequest: true,
    ready: async (page) => {
      await heading(page, /Models and providers|Модели и провайдеры/i)
      await expect(page).toHaveURL(/[?&]section=catalog(?:&|$)/)
      await page.getByRole('tab', { name: /Providers|Провайдеры/i }).click()
      await expect(
        page.getByRole('heading', { level: 2, name: /Providers|Провайдеры/i }),
      ).toBeVisible()
      await expect(
        page
          .getByRole('list', { name: /Providers|Провайдеры/i })
          .locator('.settings-row')
          .first(),
      ).toBeVisible()
      await expect(
        page
          .getByRole('list', { name: /Providers|Провайдеры/i })
          .locator('.settings-row')
          .filter({ hasText: /[1-9][0-9]* (?:accounts?|аккаунт(?:а|ов)?)/i })
          .first(),
      ).toBeVisible()
    },
  },
  {
    name: 'admin-access',
    path: '/admin/access',
    ready: async (page) => {
      await heading(page, /API tokens|API-токены/i)
      await expect(page.getByRole('table', { name: /API tokens|API-токены/i })).toBeVisible()
      await expect(page.getByRole('searchbox')).toBeVisible()
    },
  },
  {
    name: 'admin-users',
    path: '/admin/users',
    ready: async (page) => {
      await heading(page, /Users|Пользователи/i)
      await expect(page.locator('.toolbar').getByRole('searchbox')).toBeVisible()
    },
  },
  {
    name: 'admin-system',
    path: '/admin/system',
    ready: async (page) => {
      await heading(page, /System|Система/i)
      await expect(page.locator('.health-list > div').first()).toBeVisible()
      await expect(page.locator('.mcp-capability-summary .badge')).toBeVisible()
      await expect(
        page.getByRole('listitem', { name: /System prompt|Системный промпт/i }),
      ).toBeVisible()
    },
  },
]

test.describe('Visual QA (live backend)', () => {
  for (const scenario of scenarios) {
    test(scenario.name, async ({ page }, testInfo) => {
      test.setTimeout(scenario.name === 'graph' ? 180_000 : 60_000)
      const issues = watchBrowserIssues(page, { failOnAbortedGet: true })
      await configureScope(page, workspaceId, libraryId)
      await openLibraryPage(
        page,
        scenario.path,
        scenario.requiresConfiguredLibraryRequest ? libraryId : undefined,
      )
      await scenario.ready(page)
      await expectAuthenticatedPage(page)
      await expectNoErrorState(page)

      const fileName = `${testInfo.project.name}-${scenario.name}.png`
      const screenshot = await page.screenshot({
        path: `visual-qa/screenshots/${fileName}`,
        fullPage: true,
      })
      expect(screenshot).not.toHaveLength(0)
      await issues.assertClean()
    })
  }

  test('admin-library-detail', async ({ page }, testInfo) => {
    test.setTimeout(60_000)
    const issues = watchBrowserIssues(page, { failOnAbortedGet: true })
    await configureScope(page, workspaceId, libraryId)
    await openLibraryPage(page, '/admin/libraries')
    await heading(page, /Libraries|Библиотеки/i)
    await expect(page.locator('.admin-metrics')).toBeVisible({ timeout: 30_000 })
    await expectAuthenticatedPage(page)

    const firstLibrary = page
      .getByRole('table', { name: /Libraries|Библиотеки/i })
      .locator('tbody [data-slot="row-opener"]')
      .first()
    await expect(firstLibrary).toBeVisible()
    await firstLibrary.click()

    const dialog = page.getByRole('dialog')
    await expect(dialog).toBeVisible()
    await expect(dialog.locator('.library-settings-form')).toBeVisible()
    await expect(dialog.locator('.connector-health')).toBeVisible()
    await expect(dialog.locator('.connector-health')).not.toContainText(/Loading|Загрузка/i, {
      timeout: 30_000,
    })
    await expectNoErrorState(page)

    const screenshot = await page.screenshot({
      path: `visual-qa/screenshots/${testInfo.project.name}-admin-library-detail.png`,
      fullPage: true,
    })
    expect(screenshot).not.toHaveLength(0)
    await issues.assertClean()
  })

  test('safe dashboard and document interactions', async ({ page }) => {
    test.setTimeout(90_000)
    const issues = watchBrowserIssues(page)
    await configureScope(page, workspaceId, libraryId)

    await openLibraryPage(page, '/dashboard', libraryId)
    await expect(page.locator('.dashboard-skeleton')).toHaveCount(0, { timeout: 30_000 })
    const dashboardRefresh = page.waitForResponse(
      (response) =>
        response.request().method() === 'GET' &&
        response.url().includes('/v1/ops/libraries/') &&
        response.url().endsWith('/dashboard'),
    )
    await page.getByRole('button', { name: /Refresh|Обновить/i }).click()
    expect((await dashboardRefresh).ok()).toBe(true)
    await page.getByRole('link', { name: /Ask a question|Задать вопрос/i }).click()
    await expect(page).toHaveURL(/\/assistant$/)
    await expect(page.locator('.chat-surface .composer textarea')).toBeVisible()

    await openLibraryPage(page, '/documents', libraryId)
    const table = page.getByRole('table', { name: /Documents|Документы/ })
    await expect(table).toBeVisible({ timeout: 30_000 })
    const opener = table.locator('tbody [data-slot="row-opener"]').first()
    await opener.click()
    const inspector = page.getByRole('dialog')
    const close = inspector.getByRole('button', { name: /^(Close|Закрыть)$/i })
    await expect(close).toBeFocused()
    const viewport = page.viewportSize()!
    const expand = viewport.width < 1280
    await page.setViewportSize({ width: expand ? 1440 : 320, height: viewport.height })
    if (expand) await expect(opener).toBeVisible()
    else await expect(opener).toBeHidden()
    await expect(close).toBeFocused()
    await page.keyboard.press('Escape')
    await expect(inspector).toHaveCount(0)
    await expect(opener).toBeFocused()
    await page.setViewportSize(viewport)

    const selection = table.locator('tbody').getByRole('checkbox').first()
    await selection.click()
    await expect(selection).toBeChecked()
    await selection.click()
    await expect(selection).not.toBeChecked()

    const cost = table.getByRole('columnheader', { name: /Cost|Стоимость/ })
    await expect(cost).not.toHaveAttribute('aria-sort')
    await cost.locator('.pui-data-table__sort').click()
    await expect(cost).toHaveAttribute('aria-sort', 'ascending')
    await expect(page.locator('.pui-data-table__toolbar').getByRole('button')).toHaveCount(0)
    await expectNoErrorState(page)
    await issues.assertClean()
  })

  test('safe AI scope and catalog interactions', async ({ page }, testInfo) => {
    test.skip(testInfo.project.name !== 'desktop', 'One desktop pass covers non-mutating controls')
    test.setTimeout(90_000)
    const issues = watchBrowserIssues(page, { failOnAbortedGet: true })
    await configureScope(page, workspaceId, libraryId)
    await openLibraryPage(page, '/admin/ai?scope=library&section=accounts', libraryId)
    const scope = page.getByRole('combobox', { name: /Scope|Область/i })
    await scope.click()
    await page.getByRole('option', { name: /^Instance$|^Инстанс$/i }).click()
    await expect(page).toHaveURL(/[?&]scope=instance(?:&|$)/)
    await expect(page.locator('.settings-list > .settings-row').first()).toBeVisible()
    await scope.click()
    await page.getByRole('option', { name: /^Library:|^Библиотека:/i }).click()
    await expect(page).toHaveURL(/[?&]scope=library(?:&|$)/)

    await page.getByRole('tab', { name: /Catalog|Каталог/i }).click()
    await expect(page).toHaveURL(/[?&]section=catalog(?:&|$)/)
    await page.getByRole('tab', { name: /Providers|Провайдеры/i }).click()
    await expect(
      page
        .getByRole('list', { name: /Providers|Провайдеры/i })
        .locator('.settings-row')
        .first(),
    ).toBeVisible()
    await expect(
      page
        .getByRole('list', { name: /Providers|Провайдеры/i })
        .locator('.settings-row')
        .filter({ hasText: /[1-9][0-9]* (?:accounts?|аккаунт(?:а|ов)?)/i })
        .first(),
    ).toBeVisible()
    await page.getByRole('tab', { name: /Accounts|Аккаунты/i }).click()
    await expect(page).toHaveURL(/[?&]section=accounts(?:&|$)/)
    await expect(page.locator('.settings-list > .settings-row').first()).toBeVisible()
    await expectNoErrorState(page)
    await issues.assertClean()
  })

  test('safe graph controls', async ({ page }, testInfo) => {
    test.skip(testInfo.project.name !== 'desktop', 'One desktop pass covers non-mutating controls')
    test.setTimeout(180_000)
    const issues = watchBrowserIssues(page, { failOnAbortedGet: true })
    await configureScope(page, workspaceId, libraryId)
    await openLibraryPage(page, '/graph', libraryId)
    await expect(page.locator('.graph-loading')).toHaveCount(0, { timeout: 120_000 })
    await firstGraphFrame(page, 120_000)

    const { edges } = await graphCounts(page)
    const density = page.getByRole('button', { name: /Edge density|Плотность связей/i })
    if (edges > GRAPH_EDGE_RENDER_CAP) {
      await expect(density).toHaveAttribute('aria-pressed', 'false')
      await density.click()
      await expect(density).toHaveAttribute('aria-pressed', 'true')
      await density.click()
      await expect(density).toHaveAttribute('aria-pressed', 'false')
    } else {
      await expect(density).toHaveCount(0)
    }
    await page.getByRole('button', { name: /Fit graph|Вписать граф/i }).click()
    await expect(page.locator('.graph-canvas__gl')).toBeVisible()
    await expectNoErrorState(page)
    await issues.assertClean()
  })
})
