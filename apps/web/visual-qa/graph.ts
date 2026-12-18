import { expect, type Page } from '@playwright/test'

export async function firstGraphFrame(page: Page, timeout: number) {
  const frame = await page.waitForFunction(
    () => performance.getEntriesByName('graph:first-frame', 'mark')[0]?.startTime,
    undefined,
    { timeout },
  )
  await expect(page.locator('.graph-canvas__gl')).toBeVisible()
  await expect(page.locator('.graph-canvas__preparing')).toHaveCount(0)
  return frame.jsonValue()
}

export async function graphCounts(page: Page) {
  const counts = page.locator('.graph-counts')
  async function count(label: RegExp) {
    const field = counts.getByText(label)
    await expect(field).toBeVisible()
    const value = Number.parseInt((await field.innerText()).replaceAll(/\D/g, ''), 10)
    expect(Number.isSafeInteger(value)).toBe(true)
    return value
  }
  return {
    nodes: await count(/^[\d\s,.]+\s+(nodes|узлов)$/i),
    edges: await count(/^[\d\s,.]+\s+(edges|рёбер)$/i),
  }
}
