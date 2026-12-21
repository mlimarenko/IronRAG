import {
  BookOpen,
  Bot,
  FileText,
  KeyRound,
  LayoutDashboard,
  Network,
  Settings2,
  Shield,
  SlidersHorizontal,
  UserRound,
  Webhook,
  type LucideIcon,
} from 'lucide-react'

export type NavEntry = readonly [route: string, labelKey: string, icon: LucideIcon]
export type NavGroup = readonly [groupLabelKey: string, entries: readonly NavEntry[]]

export const mainNav: readonly NavEntry[] = [
  ['/dashboard', 'nav.dashboard', LayoutDashboard],
  ['/documents', 'nav.documents', FileText],
  ['/graph', 'nav.graph', Network],
  ['/assistant', 'nav.assistant', Bot],
]

/// Eight admin entries in one undifferentiated run told a first-time operator
/// nothing about which one answers their question. The groups name the job,
/// not the software layer: you go to "materials and processing" when a
/// document is missing, to "people and access" when someone cannot sign in,
/// and to "system settings" when the answers themselves need configuring.
export const adminNav: readonly NavGroup[] = [
  ['nav.adminContent', [['/admin/libraries', 'nav.libraries', BookOpen]]],
  [
    'nav.adminPeople',
    [
      ['/admin/users', 'nav.users', UserRound],
      ['/admin/access', 'nav.access', KeyRound],
    ],
  ],
  [
    'nav.adminSystem',
    [
      ['/admin/ai', 'nav.ai', Settings2],
      ['/admin/webhooks', 'nav.webhooks', Webhook],
      ['/admin/audit', 'nav.audit', Shield],
      ['/admin/system', 'nav.system', SlidersHorizontal],
    ],
  ],
]

const sectionLabels = new Map(
  [...mainNav, ...adminNav.flatMap(([, entries]) => entries)].map(
    ([route, labelKey]) => [route, labelKey] as const,
  ),
)

function stripTrailingSlashes(value: string): string {
  let end = value.length
  while (end > 0 && value.charCodeAt(end - 1) === 47) {
    end -= 1
  }
  return end === value.length ? value : value.slice(0, end)
}

export function sectionLabelKeyForPath(
  pathname: string,
  { isAdmin, setup }: { isAdmin: boolean; setup: boolean },
): string | null {
  const path = stripTrailingSlashes(pathname.toLowerCase())
  if (!path) return 'nav.dashboard'
  if (path === '/login') return setup ? 'login.initialSetup' : 'login.signIn'
  if (!isAdmin && (path === '/admin' || path.startsWith('/admin/'))) return 'nav.admin'
  // The queue opens from Libraries, not from a sidebar entry.
  if (path === '/admin/queue') return 'admin.queueTitle'
  return sectionLabels.get(path) ?? null
}

/// The label key of the sidebar group a routed administration screen sits in,
/// or `null` for a path that is not in the sidebar. Screens use it for the
/// trail above their title, so that trail is the trail through the sidebar
/// rather than a section word the sidebar no longer shows.
export function adminGroupLabelKeyForPath(pathname: string): string | null {
  for (const [groupLabelKey, entries] of adminNav) {
    for (const [route] of entries) {
      if (pathname === route || pathname.startsWith(`${route}/`)) return groupLabelKey
    }
  }
  return null
}
