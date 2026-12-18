import { ArrowLeft, Lock } from 'lucide-react'
import { lazy } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, Route, Routes } from 'react-router-dom'
import NotFoundPage from '@/app/NotFoundPage'
import { usePreferences } from '@/app/preferences-context'
import { Button, NoticeState, PageHeader } from '@/shared/ui'

// Check the role before loading any admin screen.
const AccessAdmin = lazy(() => import('./AccessAdmin'))
const AiAdmin = lazy(() => import('./AiAdmin'))
const AuditAdmin = lazy(() => import('./AuditAdmin'))
const LibrariesAdmin = lazy(() => import('./LibrariesAdmin'))
const QueueAdmin = lazy(() => import('./QueueAdmin'))
const SystemAdmin = lazy(() => import('./SystemAdmin'))
const UsersAdmin = lazy(() => import('./UsersAdmin'))
const WebhooksAdmin = lazy(() => import('./WebhooksAdmin'))

function AdminNoAccess() {
  const { t } = useTranslation()
  return (
    <div>
      <PageHeader title={t('admin.title')} />
      <NoticeState
        title={t('admin.noAccessTitle')}
        description={t('admin.noAccessHint')}
        icon={<Lock size={26} aria-hidden="true" />}
        action={
          <Button variant="default" asChild>
            <Link to="/dashboard">
              <ArrowLeft aria-hidden="true" />
              {t('nav.dashboard')}
            </Link>
          </Button>
        }
      />
    </div>
  )
}

export default function AdminLayout() {
  const { role } = usePreferences()
  if (role !== 'admin') return <AdminNoAccess />
  return (
    <Routes>
      <Route path="libraries" element={<LibrariesAdmin />} />
      <Route path="queue" element={<QueueAdmin />} />
      <Route path="audit" element={<AuditAdmin />} />
      <Route path="ai" element={<AiAdmin />} />
      <Route path="access" element={<AccessAdmin />} />
      <Route path="users" element={<UsersAdmin />} />
      <Route path="webhooks" element={<WebhooksAdmin />} />
      <Route path="system" element={<SystemAdmin />} />
      {/* A relative redirect under this splat would append a segment on every pass. */}
      <Route path="*" element={<NotFoundPage />} />
    </Routes>
  )
}
