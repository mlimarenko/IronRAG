import { test, expect } from '@playwright/test'
import { watchBrowserIssues } from '../tests/e2e/mock-app'
import { firstGraphFrame, graphCounts } from './graph'
import { configureScope, openLibraryPage } from './scope'

const PERF_LIBRARY_ID = process.env.IRONRAG_PERF_LIBRARY_ID
const PERF_WORKSPACE_ID = process.env.IRONRAG_PERF_WORKSPACE_ID
const PERF_MIN_NODE_COUNT = Number.parseInt(process.env.IRONRAG_PERF_MIN_NODE_COUNT ?? '1000', 10)
const PERF_MIN_EDGE_COUNT = Number.parseInt(process.env.IRONRAG_PERF_MIN_EDGE_COUNT ?? '1000', 10)
const PERF_FILTER_BUDGET_MS = Number.parseInt(
  process.env.IRONRAG_PERF_FILTER_BUDGET_MS ?? '1500',
  10,
)

const hasPerfFixture = Boolean(PERF_LIBRARY_ID && PERF_WORKSPACE_ID)

test.describe('large library perf', () => {
  test.skip(!hasPerfFixture, 'IRONRAG_PERF_LIBRARY_ID and IRONRAG_PERF_WORKSPACE_ID are required')

  test.beforeEach(async ({ page }) => {
    await configureScope(page, PERF_WORKSPACE_ID, PERF_LIBRARY_ID)
  })

  test('graph page cold render + search filter latency', async ({ page }, testInfo) => {
    const issues = watchBrowserIssues(page)
    const screenshot = (state: string) =>
      page.screenshot({
        path: `visual-qa/screenshots/${testInfo.project.name}-graph-large-${state}.png`,
        fullPage: true,
      })
    await openLibraryPage(page, '/graph', PERF_LIBRARY_ID)
    const tFirstPaint = await firstGraphFrame(page, 60_000)
    console.log(`[perf] navigation to first graph frame: ${tFirstPaint} ms`)
    expect(tFirstPaint).toBeLessThan(60_000)

    const { nodes, edges } = await graphCounts(page)
    expect(nodes).toBeGreaterThanOrEqual(PERF_MIN_NODE_COUNT)
    expect(edges).toBeGreaterThanOrEqual(PERF_MIN_EDGE_COUNT)
    console.log(`[perf] toolbar: ${nodes} nodes / ${edges} edges`)

    await screenshot('cold')
    const searchInput = page.locator('.graph-toolbar').getByRole('searchbox')
    await searchInput.waitFor({ state: 'visible', timeout: 5_000 })
    const empty = page.locator('.graph-no-match')
    await expect(empty).toHaveCount(0)
    const filterStart = performance.now()
    await searchInput.fill(`__ironrag_perf_no_match_${Date.now()}__`)
    await empty.waitFor({ state: 'visible', timeout: PERF_FILTER_BUDGET_MS })
    const tFilter = performance.now() - filterStart
    console.log(`[perf] search filter apply: ${tFilter} ms (includes 250ms debounce)`)
    expect(tFilter).toBeLessThanOrEqual(PERF_FILTER_BUDGET_MS)

    await screenshot('filtered')
    await searchInput.fill('')
    await empty.waitFor({ state: 'detached', timeout: PERF_FILTER_BUDGET_MS })
    await screenshot('cleared')
    await issues.assertClean()
  })

  test('backend graph topology cold + warm', async ({ request }) => {
    const url = `/v1/knowledge/libraries/${PERF_LIBRARY_ID}/graph/preparations`
    const timings: number[] = []
    for (let i = 0; i < 5; i += 1) {
      const start = Date.now()
      const admission = await request.post(url)
      expect(admission.ok()).toBe(true)
      let preparation = await admission.json()
      expect(preparation.libraryId).toBe(PERF_LIBRARY_ID)
      const id = preparation.id as string
      while (preparation.status !== 'ready') {
        if (
          !['queued', 'validating', 'building', 'publishing', 'retrying'].includes(
            preparation.status,
          )
        )
          throw new Error(`Graph preparation ${preparation.status}`)
        await new Promise((resolve) =>
          setTimeout(resolve, Math.max(100, Math.min(preparation.retryAfterMs, 30000))),
        )
        const status = await request.get(`${url}/${encodeURIComponent(id)}`)
        expect(status.ok()).toBe(true)
        preparation = await status.json()
        expect(preparation.id).toBe(id)
        expect(preparation.libraryId).toBe(PERF_LIBRARY_ID)
      }
      const res = await request.get(`${url}/${encodeURIComponent(id)}/result`)
      expect(res.status()).toBe(200)
      const bytes = (await res.body()).byteLength
      const elapsed = Date.now() - start
      timings.push(elapsed)
      console.log(`[perf] backend topology run ${i + 1}: ${elapsed} ms, ${bytes} bytes`)
    }
    const median = [...timings].sort((a, b) => a - b)[Math.floor(timings.length / 2)]
    console.log(`[perf] backend topology median: ${median} ms`)
  })
})
