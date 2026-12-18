import { QueryClientProvider } from '@tanstack/react-query'
import { lazy, Suspense, useEffect } from 'react'
import { useTranslation } from 'react-i18next'
import { BrowserRouter, Navigate, Route, Routes, useLocation } from 'react-router-dom'
import { Toaster } from 'sonner'
import { AppProvider } from '@/shared/contexts/AppContext'
import { useApp } from '@/shared/contexts/app-context'
import { createAppQueryClient } from '@/shared/api/runtime'
import { ScreenState } from '@/shared/ui'
import { AnalyticsConsent } from './AnalyticsConsent'
import { AppShell } from './AppShell'
import { getBranding } from './branding'
import { sectionLabelKeyForPath } from './navigation'
import { returnToFromLocation } from './returnTo'
import { PreferencesProvider } from './PreferencesContext'
import { usePreferences } from './preferences-context'
import { TelemetryRouteTracker } from './TelemetryRouteTracker'
import LoginPage from '@/features/auth/LoginPage'
import DashboardPage from '@/features/dashboard/DashboardPage'

const DocumentsPage = lazy(() => import('@/features/documents/DocumentsPage'))
const GraphPage = lazy(() => import('@/features/graph/GraphPage'))
const AssistantPage = lazy(() => import('@/features/assistant/AssistantPage'))
const AdminLayout = lazy(() => import('@/features/admin/AdminLayout'))
const NotFoundPage = lazy(() => import('./NotFoundPage'))
const TelemetryConsentBridge = lazy(() =>
  import('./TelemetryConsentBridge').then((module) => ({
    default: module.TelemetryConsentBridge,
  })),
)

const queryClient = createAppQueryClient()

function AuthenticatedRoutes() {
  const { user, isLoading, isBootstrapRequired, isBootstrapMode } = useApp()
  const location = useLocation()

  if (isLoading) {
    return (
      <ScreenState scenario="loading">
        <span />
      </ScreenState>
    )
  }
  if (!user || isBootstrapRequired || isBootstrapMode) {
    // Carry the whole address, not just the path: a session that dies on a
    // filtered list must come back to that same filtered list.
    return (
      <Navigate
        to="/login"
        replace
        state={{ from: `${location.pathname}${location.search}${location.hash}` }}
      />
    )
  }
  return (
    <AppShell>
      <Suspense
        fallback={
          <ScreenState scenario="loading">
            <span />
          </ScreenState>
        }
      >
        <Routes>
          <Route path="dashboard" element={<DashboardPage />} />
          <Route path="documents" element={<DocumentsPage />} />
          <Route path="graph" element={<GraphPage />} />
          <Route path="assistant" element={<AssistantPage />} />
          <Route path="admin/*" element={<AdminLayout />} />
          <Route path="" element={<Navigate to="dashboard" replace />} />
          <Route path="*" element={<NotFoundPage />} />
        </Routes>
      </Suspense>
    </AppShell>
  )
}

// The one authority on where an authenticated visitor to /login goes. Sign-in,
// bootstrap setup and an already-live session all land here, so there is a
// single place that honours the page the user was originally heading for.
function LoginRoute() {
  const { user, isLoading, isBootstrapRequired, isBootstrapMode } = useApp()
  const location = useLocation()
  if (!isLoading && user && !isBootstrapRequired && !isBootstrapMode) {
    return <Navigate to={returnToFromLocation(location)} replace />
  }
  return <LoginPage />
}

function RouteTitle() {
  const { pathname } = useLocation()
  const { t } = useTranslation()
  const { role } = usePreferences()
  const { isBootstrapRequired, isBootstrapMode } = useApp()
  const productName = getBranding().displayName
  const labelKey = sectionLabelKeyForPath(pathname, {
    isAdmin: role === 'admin',
    setup: isBootstrapRequired || isBootstrapMode,
  })
  const title = labelKey ? `${t(labelKey)} | ${productName}` : t('notFound.title', { productName })

  useEffect(() => {
    document.title = title
  }, [title])
  return null
}

function AppRoutes() {
  return (
    <>
      <RouteTitle />
      <Routes>
        <Route path="/login" element={<LoginRoute />} />
        <Route path="/*" element={<AuthenticatedRoutes />} />
      </Routes>
    </>
  )
}

function bindNotificationEscape(region: HTMLElement | null) {
  if (!region) return
  const leave = (event: KeyboardEvent) => {
    if (event.key !== 'Escape' || !(event.target instanceof HTMLElement)) return
    event.stopPropagation()
    // Sonner restores the previous focus on blur. The page keeps its selection.
    event.target.blur()
  }
  region.addEventListener('keydown', leave)
  return () => region.removeEventListener('keydown', leave)
}

function Notifications() {
  const { theme } = usePreferences()
  const { t } = useTranslation()
  return (
    <Toaster
      ref={bindNotificationEscape}
      theme={theme}
      richColors
      containerAriaLabel={t('common.notifications')}
    />
  )
}

export default function App() {
  return (
    <QueryClientProvider client={queryClient}>
      <AppProvider>
        <PreferencesProvider>
          <BrowserRouter>
            <Suspense fallback={null}>
              <TelemetryConsentBridge />
            </Suspense>
            <TelemetryRouteTracker />
            <div className="app-frame">
              <div className="app-viewport">
                <AppRoutes />
              </div>
              <AnalyticsConsent />
            </div>
            <Notifications />
          </BrowserRouter>
        </PreferencesProvider>
      </AppProvider>
    </QueryClientProvider>
  )
}
