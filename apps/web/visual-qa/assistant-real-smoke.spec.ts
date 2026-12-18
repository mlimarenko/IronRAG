import { devices, expect, test } from '@playwright/test'
import { completedAssistantReply, watchBrowserIssues } from '../tests/e2e/mock-app'
import {
  configureScope,
  guardAssistantTurn,
  openLibraryPage,
  requireSingleAssistantRun,
} from './scope'

const workspaceId = process.env.QA_WORKSPACE_ID?.trim() ?? ''
const libraryId = process.env.QA_LIBRARY_ID?.trim() ?? ''
const assistantQuestion = process.env.QA_ASSISTANT_QUESTION?.trim() ?? ''
const expectedAnswerText = process.env.QA_ASSISTANT_EXPECTED_TEXT?.trim() ?? ''
const timeoutMs = Number(process.env.QA_ASSISTANT_TIMEOUT_MS ?? 180_000)
const isConfigured = Boolean(workspaceId && libraryId && assistantQuestion && expectedAnswerText)

test.use({
  serviceWorkers: 'block',
  trace: 'retain-on-failure',
  screenshot: 'only-on-failure',
})

test.describe('assistant smoke (live backend)', () => {
  // This release-gate suite requires an explicitly configured live target; ordinary CI has none.
  test.skip(
    !isConfigured,
    'Set QA_WORKSPACE_ID, QA_LIBRARY_ID, QA_ASSISTANT_QUESTION, and QA_ASSISTANT_EXPECTED_TEXT to run the live assistant smoke test.',
  )

  test('returns a visible answer without a terminal request error', async ({ page }, testInfo) => {
    requireSingleAssistantRun(testInfo)
    test.setTimeout(timeoutMs + 30_000)
    const issues = watchBrowserIssues(page)

    await configureScope(page, workspaceId, libraryId)
    const previous = await openLibraryPage(page, '/assistant', libraryId)
    if (!previous || previous.some((item) => item.workspaceId !== workspaceId)) {
      throw new Error('Could not confirm the workspace of the conversation list')
    }
    await expect(page.getByRole('heading', { name: /Вход|Login/i })).toHaveCount(0)

    await expect(page.locator('.message-list .chat-empty')).toBeVisible()
    const guard = await guardAssistantTurn(
      page,
      workspaceId,
      libraryId,
      assistantQuestion,
      previous,
    )
    const [target, turn] = await Promise.all([
      guard.created,
      guard.waitForTurn(),
      page
        .getByRole('textbox', { name: /Задайте вопрос|Ask a question/i })
        .fill(assistantQuestion)
        .then(() => page.getByRole('button', { name: /^(Отправить|Send)$/ }).click()),
    ])
    expect(turn.url()).toBe(target)
    expect(turn.ok()).toBe(true)

    const reply = completedAssistantReply(page)
    await expect(reply).toBeVisible({ timeout: timeoutMs })
    await expect(reply).toContainText(expectedAnswerText)
    await expect(reply).not.toContainText(/Запрос не прошёл|Request failed|internal server error/i)
    await expect(page.locator('.message-list').getByRole('alert')).toHaveCount(0)
    await page.setViewportSize(devices['Pixel 7'].viewport)
    await expect(reply).toBeVisible()
    await expect(reply).toContainText(expectedAnswerText)
    await issues.assertClean()
    guard.assertSingleTurn()
  })
})
