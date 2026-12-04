import { expect, test } from '@playwright/test'

import { openMockedApp, selectAssistantConversation } from './mock-app'

const session = {
  id: 'assistant-copy-conversation',
  libraryId: 'library-demo-1',
  workspaceId: 'workspace-alpha',
  title: 'Saved answer for copying',
  conversationState: 'active',
  createdAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  turnCount: 1,
}
const answer = 'Keep the **original formatting**.\n\nCopy both lines, including punctuation.'

for (const [width, theme] of [
  [1440, 'dark'],
  [320, 'light'],
] as const) {
  test(`clipboard denial lets the reader copy manually at ${width}px`, async ({
    page,
  }, testInfo) => {
    await page.setViewportSize({ width, height: width === 320 ? 640 : 900 })
    await page.addInitScript((selectedTheme) => {
      localStorage.setItem('ironrag.v1.locale', 'en')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(selectedTheme))
    }, theme)
    await page.route(
      (url) => url.pathname === '/assistant',
      async (route) => {
        const html = await route.fetch()
        await route.fulfill({
          response: html,
          headers: { ...html.headers(), 'Permissions-Policy': 'clipboard-write=()' },
        })
      },
    )
    await openMockedApp(page, '/assistant', {
      authenticated: true,
      telemetryConsent: 'denied',
      querySessions: [session],
      queryConversations: {
        [session.id]: {
          session,
          messages: [
            {
              id: 'saved-answer',
              role: 'assistant',
              content: answer,
              timestamp: session.updatedAt,
            },
          ],
        },
      },
    })
    await selectAssistantConversation(page, session.title)
    const copy = page.getByRole('button', { name: 'Copy message' })
    await copy.focus()
    await page.keyboard.press('Enter')

    const dialog = page.getByRole('dialog', { name: 'Copy manually' })
    const text = dialog.getByRole('textbox', { name: 'Text to copy' })
    await expect(text).toBeFocused()
    await expect(text).toHaveValue(answer)
    await expect(text).toHaveJSProperty('selectionStart', 0)
    await expect(text).toHaveJSProperty('selectionEnd', answer.length)
    await expect(page.getByText('Copied', { exact: true })).toHaveCount(0)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath(`assistant-copy-${width}-${theme}.png`) })

    await page.keyboard.press('Escape')
    await expect(dialog).toBeHidden()
    await expect(copy).toBeFocused()
  })
}
