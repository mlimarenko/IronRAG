import { expect, test, type Page } from '@playwright/test'
import { openMockedApp, waitForRouteData, watchBrowserIssues } from './mock-app'

const id = 'editor-document'

for (const { width, theme, fileName, mimeType, body } of [
  {
    width: 1440,
    theme: 'light',
    fileName: 'Guide.md',
    mimeType: 'text/markdown',
    body: '\uFEFFGuide\r\n',
  },
  { width: 320, theme: 'dark', fileName: 'Смета.json', mimeType: 'application/json', body: '{}' },
]) {
  const openDocument = async (page: Page) => {
    await page.setViewportSize({ width, height: width === 320 ? 568 : 900 })
    await page.addInitScript((theme) => {
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
    }, theme)
    await waitForRouteData(
      page,
      () =>
        openMockedApp(page, `/documents?documentId=${id}`, {
          authenticated: true,
          telemetryConsent: 'denied',
          documents: {
            document: { id, fileName, mimeType, body: 'Rendered preview' },
            revisions: [
              {
                id: 'source',
                revisionNumber: 1,
                mimeType,
                body,
                documentHint: 'Old',
                languageCode: 'en',
              },
            ],
          },
        }),
      (url) => url.pathname === `/v1/content/documents/${id}`,
    )
    await expect(page.getByRole('heading', { name: fileName })).toBeVisible()
    return page.getByRole('button', { name: 'Edit', exact: true })
  }

  test(`saves the original ${fileName} as a text revision at ${width}px`, async ({ page }) => {
    const issues = watchBrowserIssues(page)
    const writes: unknown[] = []
    page.on('request', (request) => {
      if (request.method() === 'POST' && request.url().endsWith(`/documents/${id}/revisions`)) {
        writes.push(request.postDataJSON())
      }
    })
    const edit = await openDocument(page)
    const hint = width === 320 ? null : 'New reference'
    const editHint = page.getByRole('button', { name: 'Edit hint' })
    await editHint.click()
    const hintField = page.getByRole('textbox', { name: /Assistant hint/ })
    await expect(hintField).toBeFocused()
    await expect(hintField).toHaveValue('Old')
    await hintField.fill(hint ?? '')
    await page.getByRole('button', { name: 'Save', exact: true }).click()
    await expect(editHint).toBeFocused()
    await editHint.press('Enter')
    await expect(hintField).toHaveValue(hint ?? '')
    await hintField.fill('Discard this change')
    await page.getByRole('button', { name: 'Cancel', exact: true }).click()
    await expect(editHint).toBeFocused()
    await edit.click()
    const editor = page.getByRole('dialog', { name: 'Document Editor' })
    const field = editor.getByRole('textbox', { name: fileName })
    await expect(field).toHaveValue(width === 320 ? '{}' : 'Guide\n')
    await expect(field).toBeFocused()
    const save = editor.getByRole('button', { name: /save and reprocess/i })
    await expect(save).toBeDisabled()
    const markdown = mimeType === 'application/json' ? '{"volume": 0}\n' : '## Guide\n'
    await field.fill(markdown)
    await expect(save).toBeEnabled()
    await field.press('Tab')
    await expect(save).toBeFocused()
    await save.press('Enter')
    await expect(editor).toBeHidden()
    await expect(edit).toBeFocused()
    expect(writes).toEqual([
      expect.objectContaining({
        mode: 'replace',
        baseRevisionId: 'source',
        fileName,
        mimeType,
        markdown: width === 320 ? markdown : '\uFEFF## Guide\r\n',
        documentHint: hint,
        languageCode: 'en',
      }),
    ])
    await issues.assertClean()
  })

  test(`asks before discarding a draft and returns focus at ${width}px`, async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    const edit = await openDocument(page)
    await edit.press('Enter')
    const editor = page.getByRole('dialog', { name: 'Document Editor' })
    const field = editor.getByRole('textbox', { name: fileName })
    await field.fill('Local draft')
    await field.press('Escape')
    const discard = page.getByRole('dialog', { name: 'Unsaved changes' })
    await expect(discard.getByRole('button', { name: 'Cancel' })).toBeFocused()
    await page.screenshot({ path: testInfo.outputPath('unsaved.png') })
    await page.keyboard.press('Escape')
    await expect(field).toBeFocused()
    await expect(field).toHaveValue('Local draft')
    await editor.getByRole('button', { name: 'Close', exact: true }).click()
    await discard.getByRole('button', { name: 'Close without saving' }).click()
    await expect(editor).toBeHidden()
    await expect(edit).toBeFocused()
    await issues.assertClean()
  })
}

for (const { width, code, ru } of [
  { width: 320, code: 'visibility_binding_conflict', ru: false },
  { width: 1440, code: 'conflicting_mutation', ru: false },
  { width: 320, code: 'conflicting_mutation', ru: true },
  { width: 1440, code: 'visibility_binding_conflict', ru: true },
  { width: 320, code: 'not_found', ru: true },
  { width: 1440, code: 'not_found', ru: false },
] as const) {
  test(`preserves competing hint and text drafts on ${code} at ${width}px ${ru ? 'ru dark' : 'en light'}`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: width === 320 ? 568 : 900 })
    await page.addInitScript((ru) => {
      localStorage.setItem('ironrag.v1.locale', ru ? 'ru' : 'en')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify(ru ? 'dark' : 'light'))
    }, ru)
    const labels = ru
      ? {
          editHint: 'Редактировать подсказку',
          hint: /Подсказка для ассистента/,
          save: 'Сохранить',
          cancel: 'Отменить',
          edit: 'Изменить',
          editor: 'Редактор документа',
          saveText: /Сохранить и обработать/,
          textChanged: 'Исходный документ изменился',
        }
      : {
          editHint: 'Edit hint',
          hint: /Assistant hint/,
          save: 'Save',
          cancel: 'Cancel',
          edit: 'Edit',
          editor: 'Document Editor',
          saveText: /save and reprocess/i,
          textChanged: 'The original has changed',
        }
    const errorText =
      code === 'conflicting_mutation'
        ? ru
          ? 'Другое изменение выполняется.'
          : 'Another change is in progress.'
        : ru
          ? 'Документ или подсказка изменились.'
          : 'The document or hint changed.'
    const writes: unknown[] = []
    const textWrites: unknown[] = []
    page.on('request', (request) => {
      if (request.method() === 'PATCH' && request.url().endsWith(`/documents/${id}`)) {
        writes.push(request.postDataJSON())
      }
      if (request.method() === 'POST' && request.url().endsWith(`/documents/${id}/revisions`)) {
        textWrites.push(request.postDataJSON())
      }
    })
    await openMockedApp(page, `/documents?documentId=${id}`, {
      authenticated: true,
      documents: {
        document: { id, fileName: 'Guide.md', mimeType: 'text/markdown', body: 'preview' },
        revisions: [{ id: 'source', revisionNumber: 1, body: 'Original\n', documentHint: 'Old' }],
        hintConflict: { code, currentHint: 'Fresh hint' },
        textConflict: { currentHint: null },
      },
    })
    await page.getByRole('button', { name: labels.editHint }).click()
    const hint = page.getByRole('textbox', { name: labels.hint })
    await hint.fill('My hint draft')
    const refreshed = page.waitForResponse(
      (response) =>
        response.url().endsWith(`/documents/${id}`) && response.request().method() === 'GET',
    )
    await page.getByRole('button', { name: labels.save, exact: true }).click()
    await refreshed
    const error = page.getByRole('alert').filter({ hasText: errorText })
    await expect(error).toBeVisible()
    await expect(error).toHaveCount(1)
    await expect(hint).toHaveAttribute('aria-invalid', 'true')
    await expect(hint).toHaveAccessibleDescription(new RegExp(errorText.replaceAll('.', '\\.')))
    await expect(hint).toHaveValue('My hint draft')
    expect(writes).toEqual([
      { documentHint: 'My hint draft', base: { revisionId: 'source', documentHint: 'Old' } },
    ])
    await expect(page.getByText('CANARY-RAW-BACKEND-DETAIL')).toHaveCount(0)
    await page.getByRole('button', { name: labels.save, exact: true }).click()
    await expect.poll(() => writes.length).toBe(2)
    await expect(error).toBeVisible()
    await expect(error).toHaveCount(1)
    expect(writes[1]).toEqual(writes[0])
    const cancel = page.getByRole('button', { name: labels.cancel, exact: true })
    await cancel.scrollIntoViewIfNeeded()
    await expect(cancel).toBeInViewport()
    await cancel.click()
    await expect(error).toHaveCount(0)
    await page.getByRole('button', { name: labels.editHint }).click()
    await expect(hint).toHaveValue('Fresh hint')
    await expect(error).toHaveCount(0)
    await page.getByRole('button', { name: labels.cancel, exact: true }).click()
    await page.getByRole('button', { name: labels.edit, exact: true }).click()
    const editor = page.getByRole('dialog', { name: labels.editor })
    await expect(error).toHaveCount(0)
    const field = editor.getByRole('textbox', { name: 'Guide.md' })
    await field.fill('My text draft')
    const saveText = editor.getByRole('button', { name: labels.saveText })
    await saveText.scrollIntoViewIfNeeded()
    await expect(saveText).toBeInViewport()
    await saveText.click()
    await expect(editor.getByText(labels.textChanged, { exact: false })).toBeVisible()
    await expect(field).toHaveValue('My text draft')
    expect(textWrites).toEqual([
      expect.objectContaining({
        baseRevisionId: 'source',
        documentHint: 'Fresh hint',
        markdown: 'My text draft',
      }),
    ])
    await expect(page.getByText('CANARY-RAW-BACKEND-DETAIL')).toHaveCount(0)
    await page.keyboard.press('Escape')
    await page
      .getByRole('button', { name: ru ? 'Закрыть без сохранения' : 'Close without saving' })
      .click()
    await expect(editor).toBeHidden()
    await page.getByRole('button', { name: labels.editHint }).click()
    await expect(hint).toHaveValue('')
    expect(textWrites).toHaveLength(1)
  })
}
