import { expect, test } from '@playwright/test'

import type { AuditEventResponse } from '../../src/shared/api/generated'
import type { BrowserMockConfig } from '../../src/shared/api/mocks/e2e'
import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { openMockedApp, watchBrowserIssues } from './mock-app'

const surfaces = ['rest', 'mcp', 'worker']

// 26 events: with a page of 25 the needle actor is on the second page, so a
// matching search proves the whole dataset is searched, not the page in view.
const auditItems: AuditEventResponse[] = Array.from({ length: 26 }, (_, index) => {
  const needle = index === 25
  const systemActor = index % 5 === 0 && !needle
  return {
    id: `audit-${String(index).padStart(2, '0')}`,
    createdAt: `2026-09-${String(26 - index).padStart(2, '0')}T10:00:00Z`,
    actionKind: needle ? 'audit.fixture.needle' : `audit.fixture.event_${index}`,
    actorPrincipalId: systemActor ? null : `actor-${index}`,
    ...(needle
      ? {
          assistantCall: {
            queryExecutionId: 'query-needle',
            models: [{ providerKind: 'openai_compatible', modelName: 'atlas' }],
            totalCost: '0.125',
            currencyCode: 'USD',
            providerCallCount: 2,
            costCoverage: 'partial',
            unpricedProviderCallCount: 1,
          },
        }
      : {}),
    ...(systemActor
      ? {}
      : {
          actorPrincipal: {
            id: `actor-${index}`,
            principalKind: 'user',
            status: 'active',
            displayLabel: needle ? 'Needle User' : `Actor ${String(index).padStart(2, '0')}`,
          },
        }),
    resultKind: index % 4 === 0 ? 'failed' : 'succeeded',
    surfaceKind: surfaces[index % surfaces.length] ?? 'rest',
    redactedMessage: index % 4 === 0 ? `boom failure ${'detail_token_'.repeat(40)}` : 'ok',
    subjects: [],
  }
})

const audit: NonNullable<BrowserMockConfig['audit']> = { items: auditItems }

for (const [viewport, width, theme] of [
  ['desktop-light', 1440, 'light'],
  ['desktop-dark', 1440, 'dark'],
  ['mobile-light', 320, 'light'],
  ['mobile-dark', 320, 'dark'],
] as const) {
  test(`audit grid searches the whole set, sorts and value-filters on ${viewport}`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: 844 })
    await page.addInitScript((theme) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
    }, theme)
    await openMockedApp(page, '/admin/audit?workspaceId=workspace-alpha&pageSize=25', {
      authenticated: true,
      audit,
      workspaces: [
        {
          id: 'workspace-alpha',
          slug: 'workspace-alpha',
          name: 'Operational reference workspace with a long descriptive scope name',
        },
      ],
      libraries: [
        catalogLibrary({
          displayName: 'Operational reference library with a long descriptive scope name',
        }),
      ],
    })
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme)

    const table = page.getByRole('table')
    await expect(table).toBeVisible()
    await expect(table.locator('tbody tr')).toHaveCount(25)
    // Hidden document overflow is not containment: controls must fit the actual
    // viewport, and rich audit details must leave all desktop columns visible.
    const layout = await page.evaluate(() => {
      const controls = [
        ...document.querySelectorAll(
          '.pui-data-table__toolbar input[type=search], .pui-data-table__toolbar [role=combobox]',
        ),
      ]
      const scroll = document.querySelector('.pui-data-table__region')!
      return {
        controls: controls.map((element) => {
          const { left, right } = element.getBoundingClientRect()
          return { left, right }
        }),
        tableWidth: scroll.scrollWidth,
        availableWidth: scroll.clientWidth,
      }
    })
    expect(layout.controls).toHaveLength(3)
    for (const control of layout.controls) {
      expect(control.left).toBeGreaterThanOrEqual(0)
      expect(control.right).toBeLessThanOrEqual(width)
    }
    if (width === 1440) {
      expect(layout.tableWidth).toBeLessThanOrEqual(layout.availableWidth)
    } else {
      const scroll = page.locator('.pui-data-table__region')
      await scroll.focus()
      await page.keyboard.press('ArrowRight')
      await expect(scroll).toBeFocused()
      await expect(scroll).toHaveCSS('outline-style', 'solid')
      await expect.poll(() => scroll.evaluate((region) => region.scrollLeft)).toBeGreaterThan(0)
    }
    expect(
      await page.evaluate(() => ({
        width: innerWidth,
        scroll: document.documentElement.scrollWidth,
      })),
    ).toEqual({ width, scroll: width })

    const next = page.getByRole('button', { name: 'Next', exact: true })
    const previous = page.getByRole('button', { name: 'Previous', exact: true })
    await next.press('Enter')
    await expect(table.getByText('Needle User')).toBeVisible()
    await expect(page.getByText('Row 26 of 26')).toBeVisible()
    await expect(next).toBeFocused()
    await previous.press('Space')
    await expect(table.locator('tbody tr')).toHaveCount(25)
    await expect(previous).toBeFocused()
    await expect(page.getByText('1–25 of 26')).toBeVisible()

    // The needle belongs to a row beyond the first 25.
    const search = page.getByRole('searchbox').first()
    await search.fill('Needle User')
    await expect(table.getByText('Needle User')).toBeVisible()
    await expect(table.getByText('Actor 24', { exact: true })).toHaveCount(0)
    await expect(table.getByText('openai_compatible:atlas')).toBeVisible()
    await expect(
      table.getByText('USD 0.125 · partial, 1 unpriced · 2 completed calls'),
    ).toBeVisible()
    const inclusion = page.getByRole('checkbox', { name: 'Assistant model and cost' })
    await page.getByText('Assistant model and cost', { exact: true }).click()
    await expect(inclusion).not.toBeChecked()
    await expect(table.getByText('openai_compatible:atlas')).toHaveCount(0)
    await inclusion.focus()
    await inclusion.press('Space')
    await expect(inclusion).toBeChecked()
    await expect(table.getByText('openai_compatible:atlas')).toBeVisible()
    await page.screenshot({
      path: testInfo.outputPath(`audit-assistant-${viewport}.png`),
      fullPage: true,
    })
    // A copied displayed second resolves to the off-page timestamp through
    // typed hints, not through a coincidentally matching ISO date string.
    const displayedDate = await table.locator('time').textContent()
    expect(displayedDate).toBeTruthy()
    const dateRequest = page.waitForRequest((request) => {
      const url = new URL(request.url())
      return url.pathname === '/v1/audit/events' && url.searchParams.get('search') === displayedDate
    })
    await search.fill(displayedDate!)
    const dateParams = new URL((await dateRequest).url()).searchParams
    expect(JSON.parse(dateParams.get('searchHints')!)).toHaveProperty('createdAtRange')
    await expect(table.getByText('Needle User')).toBeVisible()
    await expect(table.locator('tbody tr')).toHaveCount(1)
    await search.fill('')

    // Every data header sorts; the header states the direction it was given.
    const actorHeader = table.getByRole('columnheader', { name: /Actor/i })
    await actorHeader.getByRole('button', { name: /Sort ascending/ }).click()
    await actorHeader.getByRole('button', { name: /Sort descending/ }).click()
    await expect(actorHeader).toHaveAttribute('aria-sort', 'descending')

    // Every data header filters by value over the whole filtered set.
    await table.getByRole('button', { name: /^Values in Result/ }).click()
    const failed = page
      .getByRole('dialog', { name: 'Result' })
      .getByRole('checkbox', { name: /^Failed/ })
    await failed.click()
    await expect(failed).toBeChecked()
    await page.keyboard.press('Escape')
    await expect(table.getByText('boom failure').first()).toBeVisible()

    await page.screenshot({ path: testInfo.outputPath(`audit-${viewport}.png`), fullPage: true })
    await issues.assertClean()
  })
}

test('an audit column filter is keyboard reachable and Escape returns focus to its trigger', async ({
  page,
}) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await openMockedApp(page, '/admin/audit', { authenticated: true, audit })
  const trigger = page
    .getByRole('table')
    .getByRole('button', { name: /^Values in / })
    .first()
  await trigger.focus()
  await page.keyboard.press('Enter')
  await expect(page.getByRole('dialog')).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(trigger).toBeFocused()
  await issues.assertClean()
})
