import { expect, test } from '@playwright/test'

import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { shellViewerFixture } from '../../src/shared/api/mocks/fixtures/iam-session-resolve'
import { openMockedApp, selectAssistantConversation, watchBrowserIssues } from './mock-app'

for (const [width, locale, theme] of [
  [1440, 'en', 'light'],
  [320, 'ru', 'dark'],
] as const) {
  test(`missing query bindings lead to the current library at ${width}px`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: 900 })
    await page.addInitScript(
      ({ locale, theme }) => {
        localStorage.setItem('ironrag.v1.locale', locale)
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      },
      { locale, theme },
    )
    const library = catalogLibrary({
      runtimeReadiness: { missingBindingPurposes: ['extract_text', 'query_answer'] },
    })
    await openMockedApp(page, '/assistant', {
      authenticated: true,
      telemetryConsent: 'denied',
      libraries: [library],
      ai: {},
    })
    const alert = page.getByRole('main').getByRole('alert')
    await expect(alert).toContainText(locale === 'ru' ? 'Генерация ответов' : 'Answer Generation')
    await expect(alert).not.toContainText(/Понимание документов|Document Understanding/)
    if (width === 320) await page.addStyleTag({ content: 'html { font-size: 200% !important }' })
    const link = page.getByRole('link', {
      name: locale === 'ru' ? 'Настроить привязки' : 'Configure bindings',
    })
    await expect(link).toHaveAttribute('href', `/admin/ai?scope=library&lib=${library.id}`)
    await link.focus()
    await expect(link).toBeFocused()
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
    await page.screenshot({ path: testInfo.outputPath('missing-bindings.png') })
    if (width === 320) await link.click()
    else await link.press('Enter')
    await expect(
      page.getByRole('tab', { name: locale === 'ru' ? 'Привязки' : 'Bindings', selected: true }),
    ).toBeVisible()
    await issues.assertClean()
  })
}

test('a reader gets help instead of a link to restricted settings', async ({ page }) => {
  const issues = watchBrowserIssues(page, { readOnly: true })
  await openMockedApp(page, '/assistant', {
    authenticated: true,
    telemetryConsent: 'denied',
    viewer: { ...shellViewerFixture, role: 'viewer', isAdmin: false, accessLabel: 'Viewer' },
    libraries: [catalogLibrary({ runtimeReadiness: { missingBindingPurposes: ['agent'] } })],
  })
  const main = page.getByRole('main')
  await expect(main.getByRole('alert')).toContainText('Ask an administrator')
  await expect(main.locator('a[href^="/admin/ai"]')).toHaveCount(0)
  await issues.assertClean()
})

const title =
  'A long existing conversation title with enough words to wrap across several header lines, including additional context that also exceeds the desktop conversation column'
const session = {
  conversationState: 'active',
  createdAt: '2026-01-01T00:00:00Z',
  id: 'session-header',
  libraryId: 'library-demo-1',
  title,
  turnCount: 1,
  updatedAt: '2026-01-01T00:00:00Z',
  workspaceId: 'workspace-alpha',
}

for (const [width, theme] of [
  [1440, 'dark'],
  [390, 'light'],
  [320, 'dark'],
] as const) {
  test(`the assistant fits a long conversation and a saved failure at ${width}px`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    await page.setViewportSize({ width, height: width === 390 ? 844 : 900 })
    await page.emulateMedia({ reducedMotion: 'reduce' })
    await page.addInitScript((selectedTheme) => {
      localStorage.setItem('ironrag.v1.locale', 'en')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(selectedTheme))
    }, theme)
    await openMockedApp(page, '/assistant', {
      authenticated: true,
      telemetryConsent: 'denied',
      querySessions: [session],
      queryConversations: {
        [session.id]: {
          session,
          messages: [
            {
              id: 'existing-question',
              role: 'user',
              content: 'Where is the retention period documented?',
              timestamp: session.createdAt,
            },
            {
              id: 'existing-answer',
              role: 'assistant',
              content: 'The retention period is set in the library policy.',
              timestamp: session.createdAt,
              executionId: 'execution-header',
            },
            {
              id: 'follow-up-question',
              role: 'user',
              content: 'Does a change affect existing snapshots?',
              timestamp: session.createdAt,
            },
            {
              id: 'execution-failed',
              executionId: 'execution-failed',
              role: 'assistant',
              content: 'query_agent_loop_failed',
              timestamp: session.createdAt,
            },
          ],
        },
      },
    })
    const history = page.getByRole('button', { name: 'History', exact: true })
    const newConversation = page.getByRole('button', { name: 'New conversation', exact: true })
    await expect(history).toHaveCount(1)
    await expect(newConversation).toHaveCount(1)
    await selectAssistantConversation(page, title)
    const heading = page.locator('.chat-toolbar').getByText(title, { exact: true })
    await expect(heading).toBeVisible()
    await expect(
      page.getByText('The retention period is set in the library policy.', { exact: true }),
    ).toBeVisible()
    await expect(page.locator('.message-list').getByRole('alert')).toHaveText(
      'Could not get an answer.',
    )
    await expect(page.locator('.message-list')).not.toContainText('query_agent_loop_failed')
    await expect(page.getByRole('button', { name: 'Retry', exact: true })).toHaveCount(0)
    const details = page.getByRole('button', { name: 'Request details', exact: true })
    await expect(details).toHaveCount(1)
    await expect(details).toBeEnabled()

    const geometry = await heading.evaluate((label) => {
      const header = label.closest('.chat-toolbar')!
      const bounds = header.getBoundingClientRect()
      const box = label.getBoundingClientRect()
      const composer = document.querySelector('.composer')!.getBoundingClientRect()
      const list = document.querySelector('.message-list')!.getBoundingClientRect()
      return {
        titleContained:
          box.top >= bounds.top &&
          box.bottom <= bounds.bottom &&
          box.left >= bounds.left &&
          box.right <= bounds.right,
        composerVisible: composer.bottom <= window.innerHeight && composer.top >= list.bottom - 1,
        noOverlappingControls: [...header.querySelectorAll('button')].every((button) => {
          const action = button.getBoundingClientRect()
          return (
            action.left >= box.right ||
            action.right <= box.left ||
            action.top >= box.bottom ||
            action.bottom <= box.top
          )
        }),
        noHorizontalOverflow: document.documentElement.scrollWidth <= window.innerWidth,
      }
    })
    expect(geometry).toEqual({
      titleContained: true,
      composerVisible: true,
      noOverlappingControls: true,
      noHorizontalOverflow: true,
    })
    const historyLabelStaysTogether = await history.evaluate((button) => {
      const label = [...button.childNodes].find(
        (node) => node.nodeType === Node.TEXT_NODE && node.textContent?.trim(),
      )
      if (!label) return false
      const range = document.createRange()
      range.selectNodeContents(label)
      return range.getClientRects().length === 1
    })
    expect(historyLabelStaysTogether).toBe(true)
    const compactActions = await history.evaluate((button) => {
      const header = button.closest('.chat-toolbar')!
      const actions = [...header.querySelectorAll('button')].map((action) =>
        action.getBoundingClientRect(),
      )
      const top = button.getBoundingClientRect().top
      return {
        singleRow: actions.every((action) => Math.abs(action.top - top) <= 1),
        touchTargets:
          window.innerWidth > 767 ||
          actions.every((action) => action.width >= 44 && action.height >= 44),
      }
    })
    expect(compactActions).toEqual({ singleRow: true, touchTargets: true })
    await history.focus()
    await page.keyboard.press('Enter')
    const drawer = page.getByRole('dialog', { name: 'History', exact: true })
    await expect(drawer).toBeVisible()
    await expect(drawer.getByRole('button', { name: title, exact: true })).toBeVisible()
    await expect(drawer.getByRole('button', { name: 'New conversation', exact: true })).toHaveCount(
      0,
    )
    await expect(page.getByRole('dialog')).toHaveCount(1)
    await page.keyboard.press('Escape')
    await expect(history).toBeFocused()
    await page.locator('.composer textarea').fill('Where can I check the current snapshot?')
    await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeEnabled()
    await page.screenshot({ path: testInfo.outputPath(`assistant-${width}-${theme}.png`) })
    await issues.assertClean()
  })
}
