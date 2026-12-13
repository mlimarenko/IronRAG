import { Fragment, useEffect, useMemo, useState, type ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogTitle,
  DialogTrigger,
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui'
import {
  AlertTriangle,
  BarChart3,
  BookText,
  ChevronsUpDown,
  GitBranch,
  LogOut,
  Menu,
  PanelLeftClose,
  Search,
  UserRound,
  X,
} from 'lucide-react'
import { NavLink, useNavigate } from 'react-router-dom'
import { useTranslation } from 'react-i18next'
import { versionApi } from '@/shared/api/version'
import { useApp } from '@/shared/contexts/app-context'
import { BUILD_VERSION_TAG, formatVersionTag } from '@/shared/lib/build-version'
import {
  readTelemetryConsentState,
  subscribeTelemetryConsent,
  type TelemetryConsentState,
} from '@/shared/lib/telemetry/consent'
import { requestTelemetryConsent } from '@/shared/lib/telemetry/accountConsent'
import { ActionGroup, Badge, Button, IconButton } from '@/shared/ui'
import { Tooltip } from '@/shared/Tooltip'
import { Brand } from './Brand'
import { getBranding } from './branding'
import { CommandPalette } from './CommandPalette'
import { adminNav, mainNav } from './navigation'
import { ScopeSwitcher } from './ScopeSwitcher'
import { ScopeSwitcherContext } from './scope-switcher-context'
import { themeLabelKeys, usePreferences } from './preferences-context'

const REMEMBERED_RELEASE_MS = 12 * 60 * 60 * 1000
const REPOSITORY_URL = 'https://github.com/mlimarenko/IronRAG'
const RELEASES_URL = `${REPOSITORY_URL}/releases`

function releaseDestination(value: string | null | undefined): string {
  try {
    const url = new URL(value ?? '')
    return url.protocol === 'https:' || url.protocol === 'http:' ? url.href : RELEASES_URL
  } catch {
    return RELEASES_URL
  }
}

export function AppShell({ children }: Readonly<{ children: ReactNode }>) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const prefs = usePreferences()
  const { user, activeWorkspace, activeLibrary, logout, sessionError } = useApp()
  const [mobileOpen, setMobileOpen] = useState(false)
  const [paletteOpen, setPaletteOpen] = useState(false)
  const [scopeOpen, setScopeOpen] = useState(false)
  const [telemetryConsent, setTelemetryConsent] = useState<TelemetryConsentState>(() =>
    readTelemetryConsentState(),
  )
  const scopeSwitcherControl = useMemo(
    () => ({ openScopeSwitcher: () => setScopeOpen(true) }),
    [setScopeOpen],
  )

  useEffect(
    () => subscribeTelemetryConsent(() => setTelemetryConsent(readTelemetryConsentState())),
    [],
  )

  const telemetryEnabled = telemetryConsent.consent === 'granted'
  // The menu is signed in. Its analytics action belongs to this principal's
  // account preference only; an unresolved or other-principal state must not
  // offer a choice that the account load would silently overwrite.
  const telemetryAvailable =
    telemetryConsent.status === 'ready' && telemetryConsent.principalId === user?.id
  const telemetryToggleKey = telemetryEnabled ? 'analytics.menuDisable' : 'analytics.menuEnable'
  const telemetryLabel = telemetryAvailable ? t(telemetryToggleKey) : t('analytics.menuUnavailable')

  const isAdmin = user?.role === 'admin'
  const release = useQuery({
    queryKey: ['shell', 'latest-version'],
    queryFn: () => versionApi.getLatestVersion(),
    refetchInterval: REMEMBERED_RELEASE_MS,
    staleTime: REMEMBERED_RELEASE_MS,
  })
  const latestVersion = release.data?.latestVersion?.trim()

  const workspaceName = activeWorkspace?.name ?? t('shell.noWorkspace')
  const libraryName = activeLibrary?.name ?? t('shell.noLibrary')
  const scopeName = `${workspaceName} / ${libraryName}`
  const identity = user?.displayName ?? user?.login
  const initials = identity
    ?.trim()
    .split(/\s+/)
    .map((part) => part[0])
    .slice(0, 2)
    .join('')
    .toUpperCase()
  const shortcut = /Mac|iPhone|iPad/.test(navigator.platform) ? '⌘ K' : 'Ctrl K'

  useEffect(() => {
    const desktop = window.matchMedia('(min-width: 768px)')
    const closeDrawer = () => {
      if (desktop.matches) setMobileOpen(false)
    }
    desktop.addEventListener('change', closeDrawer)
    return () => desktop.removeEventListener('change', closeDrawer)
  }, [])

  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      if (
        event.defaultPrevented ||
        event.isComposing ||
        event.altKey ||
        event.shiftKey ||
        mobileOpen ||
        scopeOpen ||
        paletteOpen ||
        !(event.metaKey || event.ctrlKey) ||
        event.key.toLowerCase() !== 'k'
      )
        return
      if (
        event.target instanceof HTMLElement &&
        event.target.closest(
          'input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="menu"]',
        )
      ) {
        return
      }
      event.preventDefault()
      setPaletteOpen(true)
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [mobileOpen, paletteOpen, scopeOpen])

  const { sidebarCollapsed } = prefs
  const toggleLabel = t(sidebarCollapsed ? 'shell.expand' : 'shell.collapse')
  const navigation = (compact: boolean) => (
    <nav className="primary-nav" aria-label={t('shell.navigation')}>
      {mainNav.map(([href, label, Icon]) => (
        <Tooltip key={href} content={t(label)} disabled={!compact}>
          <NavLink to={href} aria-label={t(label)} onClick={() => setMobileOpen(false)}>
            <Icon size={16} aria-hidden="true" />
            <span>{t(label)}</span>
          </NavLink>
        </Tooltip>
      ))}
      {isAdmin &&
        adminNav.map(([groupLabel, items]) => (
          <Fragment key={groupLabel}>
            <div className="nav-label">{!compact && t(groupLabel)}</div>
            {items.map(([href, label, Icon]) => (
              <Tooltip key={href} content={t(label)} disabled={!compact}>
                <NavLink to={href} aria-label={t(label)} onClick={() => setMobileOpen(false)}>
                  <Icon size={16} aria-hidden="true" />
                  <span>{t(label)}</span>
                </NavLink>
              </Tooltip>
            ))}
          </Fragment>
        ))}
    </nav>
  )

  return (
    <Dialog open={mobileOpen} onOpenChange={setMobileOpen}>
      <div className={`app-shell ${sidebarCollapsed ? 'app-shell--collapsed' : ''}`}>
        <a className="skip-link" href="#main-content">
          {t('shell.skipToContent')}
        </a>
        <aside className="sidebar">
          <Tooltip content={`${getBranding().displayName}: ${toggleLabel}`}>
            <button
              type="button"
              className="sidebar-brand"
              aria-label={toggleLabel}
              aria-expanded={!sidebarCollapsed}
              onClick={() => prefs.setSidebarCollapsed(!sidebarCollapsed)}
            >
              <Brand compact={sidebarCollapsed} hint={false} />
              {!sidebarCollapsed && <PanelLeftClose size={16} aria-hidden="true" />}
            </button>
          </Tooltip>
          {navigation(sidebarCollapsed)}
        </aside>
        <DialogContent className="mobile-drawer" aria-describedby={undefined}>
          <DialogTitle className="sr-only">{t('shell.menu')}</DialogTitle>
          <DialogClose asChild>
            <button type="button" className="sidebar-brand" aria-label={t('common.close')}>
              <Brand />
              <X size={19} aria-hidden="true" />
            </button>
          </DialogClose>
          {navigation(false)}
        </DialogContent>
        <div className="app-main">
          <header className="topbar">
            <DialogTrigger asChild>
              <IconButton className="mobile-menu" label={t('shell.menu')}>
                <Menu size={20} />
              </IconButton>
            </DialogTrigger>
            <Tooltip content={scopeName}>
              <button
                type="button"
                className="context-switcher"
                aria-label={scopeName}
                aria-haspopup="dialog"
                aria-expanded={scopeOpen}
                onClick={() => setScopeOpen(true)}
              >
                <span className="context-kicker">{workspaceName}</span>
                <strong>{libraryName}</strong>
                <ChevronsUpDown size={16} aria-hidden="true" />
              </button>
            </Tooltip>
            <ActionGroup className="topbar-actions" role="group" aria-label={t('shell.actions')}>
              <Tooltip content={t('shell.command')}>
                <Button
                  size="sm"
                  className="command-trigger"
                  aria-label={t('shell.command')}
                  aria-haspopup="dialog"
                  aria-expanded={paletteOpen}
                  aria-keyshortcuts="Control+K Meta+K"
                  onClick={() => setPaletteOpen(true)}
                >
                  <Search size={16} aria-hidden="true" />
                  <span className="command-label">{t('common.search')}</span>
                  <kbd aria-hidden="true">{shortcut}</kbd>
                </Button>
              </Tooltip>
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <IconButton
                    label={t('shell.userMenu')}
                    size="icon-sm"
                    className="account-trigger"
                  >
                    {initials ? (
                      <span className="account-avatar" aria-hidden="true">
                        {initials}
                      </span>
                    ) : (
                      <UserRound size={16} aria-hidden="true" />
                    )}
                  </IconButton>
                </DropdownMenuTrigger>
                <DropdownMenuContent className="account-menu" align="end">
                  <DropdownMenuLabel className="account-identity">
                    <strong>{identity}</strong>
                    {user?.role && (
                      <span>
                        {t('common.role')}: {t(`admin.users.roles.${user.role}`)}
                      </span>
                    )}
                  </DropdownMenuLabel>
                  <DropdownMenuSeparator />
                  <DropdownMenuLabel>{t('common.theme')}</DropdownMenuLabel>
                  <DropdownMenuRadioGroup aria-label={t('common.theme')} value={prefs.theme}>
                    {(['system', 'light', 'dark'] as const).map((theme) => (
                      <DropdownMenuRadioItem
                        key={theme}
                        value={theme}
                        onSelect={() => prefs.setTheme(theme)}
                      >
                        {t(themeLabelKeys[theme])}
                      </DropdownMenuRadioItem>
                    ))}
                  </DropdownMenuRadioGroup>
                  <DropdownMenuSeparator />
                  <DropdownMenuLabel>{t('common.language')}</DropdownMenuLabel>
                  <DropdownMenuRadioGroup aria-label={t('common.language')} value={prefs.locale}>
                    <DropdownMenuRadioItem value="ru" onSelect={() => prefs.setLocale('ru')}>
                      Русский
                    </DropdownMenuRadioItem>
                    <DropdownMenuRadioItem value="en" onSelect={() => prefs.setLocale('en')}>
                      English
                    </DropdownMenuRadioItem>
                  </DropdownMenuRadioGroup>
                  <DropdownMenuSeparator />
                  {isAdmin && (
                    <DropdownMenuItem onSelect={() => void navigate('/admin/users')}>
                      <UserRound size={16} aria-hidden="true" />
                      {t('nav.users')}
                    </DropdownMenuItem>
                  )}
                  <DropdownMenuItem
                    disabled={!telemetryAvailable}
                    onSelect={() =>
                      void requestTelemetryConsent(telemetryEnabled ? 'denied' : 'granted')
                    }
                  >
                    <BarChart3 size={16} aria-hidden="true" />
                    {telemetryLabel}
                  </DropdownMenuItem>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem className="account-logout" onSelect={() => void logout()}>
                    <LogOut size={16} aria-hidden="true" />
                    {t('shell.logout')}
                  </DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
            </ActionGroup>
          </header>
          {sessionError && (
            <output className="degraded-banner">
              <AlertTriangle size={15} />
              <span>{sessionError}</span>
            </output>
          )}
          <main id="main-content" className="page-content" tabIndex={-1}>
            <div className="page-content__inner">
              <ScopeSwitcherContext.Provider value={scopeSwitcherControl}>
                {children}
              </ScopeSwitcherContext.Provider>
            </div>
          </main>
          <footer className="shell-footer">
            <div className="shell-footer__meta" aria-live="polite">
              <span className="shell-footer__build">{BUILD_VERSION_TAG}</span>
              {!release.isError && release.data?.status === 'update_available' && latestVersion && (
                <a
                  className="shell-footer__link"
                  href={releaseDestination(release.data.releaseUrl)}
                  target="_blank"
                  rel="noreferrer"
                >
                  <Badge tone="ready">
                    {t('shell.update', { version: formatVersionTag(latestVersion) })}
                  </Badge>
                </a>
              )}
            </div>
            <span className="shell-footer__divider" aria-hidden="true">
              ·
            </span>
            <a
              className="shell-footer__link"
              href={REPOSITORY_URL}
              target="_blank"
              rel="noreferrer"
            >
              <GitBranch size={12} aria-hidden="true" />
              {t('shell.github')}
            </a>
            <span className="shell-footer__divider" aria-hidden="true">
              ·
            </span>
            <a className="shell-footer__link" href="/swagger.html">
              <BookText size={12} aria-hidden="true" />
              {t('shell.apiDocs')}
            </a>
          </footer>
        </div>
        <CommandPalette open={paletteOpen} onOpenChange={setPaletteOpen} />
        <ScopeSwitcher open={scopeOpen} onOpenChange={setScopeOpen} />
      </div>
    </Dialog>
  )
}
