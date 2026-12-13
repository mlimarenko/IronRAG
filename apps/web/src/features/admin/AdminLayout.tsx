import { ArrowLeft, Lock } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { Link, Route, Routes } from 'react-router-dom'
import NotFoundPage from '@/app/NotFoundPage'
import { usePreferences } from '@/app/preferences-context'
import { Button, NoticeState, PageHeader } from '@/shared/ui'
import AccessAdmin from './AccessAdmin'
import AiAdmin from './AiAdmin'
import AuditAdmin from './AuditAdmin'
import LibrariesAdmin from './LibrariesAdmin'
import QueueAdmin from './QueueAdmin'
import SystemAdmin from './SystemAdmin'
import UsersAdmin from './UsersAdmin'
import WebhooksAdmin from './WebhooksAdmin'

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
      {/* Not a redirect. `Navigate to="libraries"` is relative, and this route
          sits under a splat, so an unknown path grew a segment per pass:
          /admin/tokens became /admin/tokens/libraries, matched here again, and
          climbed to a sixteen-kilobyte URL that never rendered anything. A
          stale link also deserves to be told it is stale rather than quietly
          landed somewhere else. */}
      <Route path="*" element={<NotFoundPage />} />
    </Routes>
  )
}
