import { expect, test, type Page } from '@playwright/test'

import type { TokenResponse } from '../../src/shared/api/generated'
import { openMockedApp, watchBrowserIssues } from './mock-app'

function token(principalId: string, label: string): TokenResponse {
  return {
    grants: [],
    label,
    principalId,
    scope: {
      kind: 'workspace',
      libraries: [],
      workspace: { displayName: 'Default Workspace', id: 'workspace-alpha' },
    },
    status: 'active',
    tokenPrefix: `irn_${principalId}`,
  }
}

const revoked = token('token-revoked', 'Revoked token')
const kept = token('token-kept', 'Kept token')

async function setView(page: Page, width: number, height: number, theme: string) {
  await page.setViewportSize({ width, height })
  await page.addInitScript(
    ({ theme }) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      localStorage.setItem('ironrag.v1.locale', 'en')
    },
    { theme },
  )
}

/**
 * Let the DELETE finish, then leave the list refresh it triggers unanswered.
 * The confirmation must not depend on that read.
 */
async function holdTokenListAfterDelete(page: Page) {
  await page.addInitScript(() => {
    const original = window.fetch.bind(window)
    let hold = false
    window.fetch = (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      const pathname = new URL(request.url, location.origin).pathname
      if (request.method === 'DELETE' && /^\/v1\/iam\/tokens\/[^/]+$/.test(pathname)) {
        const response = original(input, init)
        void response.then(() => {
          hold = true
        })
        return response
      }
      if (hold && request.method === 'GET' && pathname === '/v1/iam/tokens') {
        return new Promise<Response>(() => undefined)
      }
      return original(input, init)
    }
  })
}

for (const width of [320, 1440]) {
  test.describe(`token revocation at ${width}px`, () => {
    test.use({ hasTouch: width === 320, reducedMotion: 'reduce' })
    for (const theme of ['light', 'dark']) {
      test(`closes the confirmation without waiting for the list read in ${theme}`, async ({
        page,
      }, testInfo) => {
        const issues = watchBrowserIssues(page)
        await setView(page, width, width === 320 ? 640 : 900, theme)
        await holdTokenListAfterDelete(page)
        await openMockedApp(page, '/admin/access', {
          authenticated: true,
          telemetryConsent: 'denied',
          tokens: [revoked, kept],
        })
        const search = page.getByRole('searchbox')
        await page.getByRole('button', { name: revoked.label, exact: true }).click()
        const drawer = page.getByRole('dialog', { name: revoked.label, exact: true })
        await drawer.getByRole('button', { name: 'Revoke & delete' }).click()
        const confirm = page.getByRole('dialog', { name: 'Revoke and delete token' })
        await confirm.getByRole('button', { name: 'Revoke & delete' }).click()

        await expect(page.getByRole('dialog')).toHaveCount(0)
        await expect(search).toBeFocused()
        await expect(page.getByText(revoked.label, { exact: true })).toHaveCount(0)
        await expect(page.getByText(kept.label, { exact: true })).toBeVisible()
        await page.screenshot({
          path: testInfo.outputPath(`token-revoke-${width}-${theme}.png`),
        })
        await issues.assertClean()
      })
    }
  })
}
