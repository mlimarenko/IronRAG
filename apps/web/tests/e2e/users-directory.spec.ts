import { expect, test } from '@playwright/test'

import type { BrowserMockConfig } from '../../src/shared/api/mocks/e2e'
import { catalogLibrary } from '../../src/shared/api/mocks/fixtures/catalog-library'
import { chooseOption, expectSelectToFit, openMockedApp, watchBrowserIssues } from './mock-app'

const users: NonNullable<BrowserMockConfig['users']> = [
  {
    authProviderKind: 'local',
    displayName: 'Ada Lovelace',
    email: 'ada@example.com',
    login: 'ada',
    principalId: 'user-ada',
    role: 'admin',
  },
  {
    authProviderKind: 'oidc:6f1c2d3e',
    displayName: 'Mary Jackson',
    email: 'mary@example.com',
    login: 'oidc-0b7f4d2a9c1e8f3a5b6d7c8e9f0a1b2c3d4e5f60718293a4b5c6d7e8f9a0b1c2',
    principalId: 'user-mary',
    role: 'operator',
  },
]

test('an OIDC account shows its email, not the internal login', async ({ page }) => {
  await page.setViewportSize({ width: 1000, height: 800 })
  await openMockedApp(page, '/admin/users', { authenticated: true, users })

  await expect(page.getByText('Mary Jackson')).toBeVisible()
  await expect(page.getByText('mary@example.com')).toBeVisible()
  await expect(page.getByText(/oidc-/)).toHaveCount(0)
})

test('the selected role fits the longest Russian label', async ({ page }) => {
  await page.setViewportSize({ width: 1000, height: 800 })
  await page.addInitScript(() => {
    localStorage.setItem('ironrag.v1.locale', 'ru')
  })
  await openMockedApp(page, '/admin/users', { authenticated: true, users })

  const select = page.getByRole('combobox', { name: 'Изменить роль' }).first()
  await expect(page.getByText('Ada Lovelace')).toBeVisible()
  await expect(select).toHaveText('Администратор')
  await expectSelectToFit(select)
})

test('focus returns to the filtered directory when a deleted row disappears', async ({ page }) => {
  const issues = watchBrowserIssues(page)
  await openMockedApp(page, '/admin/users', {
    authenticated: true,
    telemetryConsent: 'denied',
    users,
  })
  const search = page.getByRole('searchbox')
  await search.fill('mary')
  const remove = page.getByRole('button', { name: 'Delete: mary@example.com' })
  await remove.press('Enter')
  const dialog = page.getByRole('dialog', { name: 'Delete user' })
  await dialog.getByRole('button', { name: 'Delete', exact: true }).press('Enter')
  await expect(dialog).toHaveCount(0)
  await expect(remove).toHaveCount(0)
  await expect(search).toBeFocused()
  await expect(search).toHaveValue('mary')
  await search.clear()
  const row = page.getByRole('article')
  await expect(row).toHaveCount(1)
  await expect(row).toContainText('Ada Lovelace')
  await issues.assertClean()
})

for (const theme of ['light', 'dark']) {
  test.describe(`user directory in ${theme}`, () => {
    test.use({ hasTouch: true, reducedMotion: 'reduce' })
    test('keeps account details and actions readable across widths', async ({ page }, testInfo) => {
      const issues = watchBrowserIssues(page, { readOnly: true })
      await page.addInitScript((theme) => {
        localStorage.setItem('ironrag.v1.locale', 'ru')
        localStorage.setItem('ironrag.v1.theme', JSON.stringify(theme))
      }, theme)
      const email = 'long.external.account.for.testing@example.com'
      await openMockedApp(page, '/admin/users', {
        authenticated: true,
        telemetryConsent: 'denied',
        users: [users[0]!, { ...users[1]!, displayName: email, email }],
      })
      const row = page.getByRole('article').filter({ hasText: email })
      await expect(row).toBeVisible()
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      for (const width of [1440, 960, 390, 320]) {
        await page.setViewportSize({ width, height: 844 })
        await page.evaluate(() => document.fonts.ready)
        await page.screenshot({ path: testInfo.outputPath(`users-${theme}-${width}.png`) })
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
        const bounds = await row.boundingBox()
        for (const control of await row.locator('button').all()) {
          const box = await control.boundingBox()
          expect(box!.height).toBeGreaterThanOrEqual(44)
          expect(box!.width).toBeGreaterThanOrEqual(44)
          expect(box!.x + box!.width).toBeLessThanOrEqual(bounds!.x + bounds!.width)
        }
      }
      await expect(row.getByText(email)).toHaveCount(1)
      const filter = page.getByRole('combobox', { name: 'Роль', exact: true })
      await page.evaluate(() => {
        document.documentElement.style.fontSize = '200%'
      })
      await page.screenshot({
        path: testInfo.outputPath(`filters-${theme}-320-200.png`),
        animations: 'disabled',
      })
      await row.scrollIntoViewIfNeeded()
      await page.screenshot({ path: testInfo.outputPath(`users-${theme}-320-200.png`) })
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320)
      await expectSelectToFit(filter)
      for (const field of await page.getByRole('article').getByRole('combobox').all()) {
        await expectSelectToFit(field)
      }
      expect(await row.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true)
      const manage = row.getByRole('button', { name: 'Управлять доступом' })
      expect(
        await manage.evaluate(
          (el) => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight,
        ),
      ).toBe(true)
      await filter.tap()
      const options = page.getByRole('listbox')
      await expect(options).toBeInViewport({ ratio: 1 })
      await expect(options.getByRole('option', { name: 'Администратор' })).toBeVisible()
      await page.screenshot({ path: testInfo.outputPath(`roles-${theme}-320-200.png`) })
      await page.keyboard.press('Escape')
      await expect(filter).toBeFocused()
      await page.evaluate(() => document.documentElement.style.removeProperty('font-size'))
      await chooseOption(filter, 'Наблюдатель')
      await page.getByRole('button', { name: 'Сбросить фильтры' }).press('Enter')
      const search = page.getByRole('searchbox')
      await expect(search).toBeFocused()
      await search.fill('long.external')
      await expect(page.getByRole('article')).toHaveCount(1)
      const remove = row.getByRole('button', { name: 'Удалить' })
      await page.setViewportSize({ width: 320, height: 480 })
      await page.evaluate(() => {
        document.documentElement.style.fontSize = '200%'
      })
      await remove.press('Enter')
      const dialog = page.getByRole('dialog')
      await expect(dialog).toContainText(email)
      await expect(dialog).not.toContainText('oidc-')
      await page.screenshot({ path: testInfo.outputPath(`delete-${theme}-320-200.png`) })
      const cancel = dialog.getByRole('button', { name: 'Отменить' })
      const confirm = dialog.getByRole('button', { name: 'Удалить', exact: true })
      await expect(cancel).toBeFocused()
      await expect(cancel).toBeInViewport({ ratio: 1 })
      await expect(confirm).toBeInViewport({ ratio: 1 })
      expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true)
      await page.setViewportSize({ width: 320, height: 320 })
      await page.keyboard.press('Tab')
      await expect(confirm).toBeFocused()
      await expect(confirm).toBeInViewport({ ratio: 1 })
      await page.screenshot({ path: testInfo.outputPath(`delete-action-${theme}-320-200.png`) })
      await page.keyboard.press('Escape')
      await expect(dialog).toHaveCount(0)
      await expect(remove).toBeFocused()
      await issues.assertClean()
    })
  })
}

test.describe('user dialogs with a touch screen', () => {
  test.use({ hasTouch: true })

  test('labels each permission with its resource and cancels without writes', async ({
    page,
  }, testInfo) => {
    const issues = watchBrowserIssues(page, { readOnly: true })
    const library = catalogLibrary({ displayName: 'Внешняя документация' })
    const workspace = { id: library.workspaceId, name: 'Проектная группа', slug: 'group' }
    await page.addInitScript(() => {
      localStorage.setItem('ironrag.v1.locale', 'ru')
      localStorage.setItem('ironrag.v1.theme', JSON.stringify('dark'))
    })
    await openMockedApp(page, '/admin/users', {
      authenticated: true,
      telemetryConsent: 'denied',
      users,
      workspaces: [workspace],
      libraries: [library],
      userAccess: {
        principalId: users[0]!.principalId,
        libraries: [],
        workspaces: [
          {
            displayName: workspace.name,
            grantId: 'workspace-query',
            workspaceId: workspace.id,
            permissionKind: 'query_run',
          },
        ],
      },
    })
    const manage = page
      .getByRole('article', { name: users[0]!.displayName })
      .getByRole('button', { name: 'Управлять доступом' })
    await manage.press('Enter')
    const dialog = page.getByRole('dialog')
    const save = dialog.getByRole('button', { name: 'Сохранить' })
    await expect(save).toBeDisabled()
    const toggle = dialog.getByRole('button', { name: 'Проектная группа', exact: true })
    await toggle.press('Enter')
    const workspacePermission = dialog.getByRole('combobox', {
      name: 'Разрешение: Проектная группа',
      exact: true,
    })
    const libraryPermission = dialog.getByRole('combobox', {
      name: /Проектная группа \/ Внешняя документация/,
    })
    const current = 'Запросы и ассистент'
    await expect(workspacePermission).toHaveText(current)
    await workspacePermission.press('Enter')
    await expect(page.getByRole('option', { name: current })).toBeFocused()
    await page.keyboard.press('Enter')
    await expect(workspacePermission).toBeFocused()
    await expect(workspacePermission).toHaveText(current)
    await expect(save).toBeDisabled()
    await chooseOption(workspacePermission, 'Администратор')
    await chooseOption(libraryPermission, 'Запись и импорт')
    await expect(save).toBeEnabled()
    for (const [width, scale] of [
      [1280, 100],
      [320, 100],
      [320, 200],
    ] as const) {
      await page.setViewportSize({ width, height: 800 })
      await page.evaluate((scale) => {
        document.documentElement.style.fontSize = `${scale}%`
      }, scale)
      await dialog.screenshot({
        path: testInfo.outputPath(`access-${width}-${scale}.png`),
        animations: 'disabled',
      })
      if (width === 1280) {
        expect((await dialog.boundingBox())!.width).toBeGreaterThan(600)
        const [resource, field] = await Promise.all([
          toggle.boundingBox(),
          workspacePermission.boundingBox(),
        ])
        expect(resource!.x + resource!.width).toBeLessThan(field!.x)
      }
      await expect(save).toBeInViewport({ ratio: 1 })
      expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true)
      const fields = dialog.getByRole('combobox')
      await expect(fields).toHaveCount(2)
      if (scale === 200) await toggle.focus()
      for (const field of await fields.all()) {
        await expectSelectToFit(field)
        if (scale === 200) {
          await page.keyboard.press('Tab')
          await expect(field).toBeFocused()
          await expect(field).toBeInViewport({ ratio: 1 })
        }
      }
      if (scale === 200) {
        await dialog.screenshot({ path: testInfo.outputPath('permission-focus.png') })
        await libraryPermission.press('Enter')
        await expect(page.getByRole('option', { name: 'Запись и импорт' })).toBeInViewport({
          ratio: 1,
        })
        await page.screenshot({ path: testInfo.outputPath('permission-options.png') })
        await page.keyboard.press('Escape')
        await expect(libraryPermission).toBeFocused()
        await expect(save).toBeEnabled()
      }
    }
    await page.evaluate(() => document.documentElement.style.removeProperty('font-size'))
    const search = dialog.getByRole('searchbox')
    await search.fill('несуществующий ресурс')
    await expect(dialog.getByText('Нет совпадений')).toBeVisible()
    await search.fill('документация')
    await expect(toggle).toHaveAccessibleDescription('Библиотек: 1')
    await toggle.tap()
    await expect(dialog.getByText(library.displayName)).toHaveCount(0)
    await search.clear()
    await expect(toggle).toHaveAttribute('aria-expanded', 'true')
    await expect(libraryPermission).toHaveText('Запись и импорт')
    await dialog.getByRole('button', { name: 'Отменить' }).tap()
    await expect(manage).toBeFocused()
    await page.emulateMedia({ forcedColors: 'active' })
    await manage.press('Enter')
    await expect(toggle).toHaveAttribute('aria-expanded', 'false')
    await expect(save).toBeDisabled()
    await toggle.press('Enter')
    await expect(libraryPermission).toHaveText('Нет доступа')
    await dialog.screenshot({ path: testInfo.outputPath('access-high-contrast.png') })
    await page.keyboard.press('Escape')
    await expect(manage).toBeFocused()
    await page.emulateMedia({ forcedColors: 'none' })
    await page.getByRole('button', { name: 'Создать' }).tap()
    const login = dialog.getByRole('textbox', { name: 'Логин', exact: true })
    await expect(login).toBeFocused()
    await login.fill('Invalid')
    await expect(login).toHaveAttribute('aria-invalid', 'true')
    await expect(login).toHaveAccessibleDescription(/строчные/)
    await expect(dialog.getByRole('button', { name: 'Создать' })).toBeDisabled()
    await dialog.screenshot({ path: testInfo.outputPath('create-320.png') })
    await page.keyboard.press('Escape')
    await expect(dialog).toHaveCount(0)
    await issues.assertClean()
  })
})
