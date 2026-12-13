import { FileText, LibraryBig, Settings2 } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { Link, useNavigate } from 'react-router-dom'

import { useApp } from '@/shared/contexts/app-context'
import { libraryBindingsPath } from '@/shared/lib/library'
import { Button, NoticeState, PageHeader } from '@/shared/ui'
import { usePreferences } from './preferences-context'
import { useScopeSwitcher } from './scope-switcher-context'

export function LibraryRequired({ title }: Readonly<{ title: string }>) {
  const { t } = useTranslation()
  const { libraries, workspaces } = useApp()
  const { role } = usePreferences()
  const scope = useScopeSwitcher()
  const canChoose = libraries.length > 0 || workspaces.length > 1
  const isAdmin = role === 'admin'

  return (
    <>
      <PageHeader title={title} />
      <NoticeState
        icon={<LibraryBig size={26} aria-hidden="true" />}
        title={t(canChoose ? 'shell.noLibrarySelected' : 'shell.noLibraries')}
        description={
          libraries.length > 0
            ? undefined
            : canChoose
              ? t('shell.otherWorkspaceHint')
              : t(isAdmin ? 'shell.createLibraryHint' : 'shell.requestLibraryAccess')
        }
        action={
          canChoose
            ? scope && (
                <Button variant="default" onClick={scope.openScopeSwitcher} aria-haspopup="dialog">
                  {t('shell.chooseLibrary')}
                </Button>
              )
            : isAdmin && (
                <Button variant="default" asChild>
                  <Link to="/admin/libraries">{t('nav.goToLibraries')}</Link>
                </Button>
              )
        }
      />
    </>
  )
}

export function DocumentsLink() {
  const { t } = useTranslation()
  return (
    <Button variant="default" asChild>
      <Link to="/documents">
        <FileText size={15} aria-hidden="true" />
        {t('nav.goToDocuments')}
      </Link>
    </Button>
  )
}

export function LibraryBindingsLink({
  libraryId,
  beforeNavigate,
}: Readonly<{
  libraryId: string
  beforeNavigate?: (follow: () => void) => void
}>) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const path = libraryBindingsPath(libraryId)
  return (
    <Button asChild>
      <Link
        to={path}
        onClick={(event) => {
          if (
            !beforeNavigate ||
            event.button !== 0 ||
            event.ctrlKey ||
            event.metaKey ||
            event.shiftKey ||
            event.altKey
          )
            return
          event.preventDefault()
          beforeNavigate(() => void navigate(path))
        }}
      >
        <Settings2 size={15} aria-hidden="true" />
        {t('nav.configureBindings')}
      </Link>
    </Button>
  )
}
