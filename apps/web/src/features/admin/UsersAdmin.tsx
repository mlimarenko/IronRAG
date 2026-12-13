import { Field, SearchBox, Select, TextField } from '@/components/ui'
import { useMemo, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ChevronDown, ChevronRight, Plus, SearchX, Trash2, UserCog, UserRound } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { Catalog, queries } from '@/shared/api'
import type {
  CatalogLibraryResponse,
  IamPermissionKind,
  SetUserAccessRequest,
  SystemRole,
  UserResponse,
} from '@/shared/api/generated'
import { useApp } from '@/shared/contexts/app-context'
import { errorMessage } from '@/shared/lib/errorMessage'
import { screenPhase } from '@/shared/lib/screenPhase'
import {
  ActionGroup,
  Badge,
  Button,
  ErrorState,
  IconButton,
  LoadingState,
  Modal,
  NoticeState,
  PageHeader,
  Panel,
} from '@/shared/ui'
import { errorStatus, userAccessOptions, useUserMutations } from './api/users'
import { useAdminBreadcrumb } from './useAdminBreadcrumb'

const ROLES: readonly SystemRole[] = ['viewer', 'operator', 'admin']
const WORKSPACE_PERMISSIONS = ['none', 'workspace_read', 'workspace_admin'] as const
const LIBRARY_PERMISSIONS = ['none', 'library_read', 'library_write'] as const
const LIBRARY_PAGE_SIZE = 200

type AccessPermission =
  (typeof WORKSPACE_PERMISSIONS)[number] | (typeof LIBRARY_PERMISSIONS)[number]
type Grants = Map<string, IamPermissionKind[]>
type AccessDraft = { etag: string; workspaces: Grants; libraries: Grants }

function nonemptyDraft(draft: AccessDraft) {
  return draft.workspaces.size || draft.libraries.size ? draft : null
}

function grantsByResource<T extends { permissionKind: IamPermissionKind }>(
  grants: readonly T[],
  resourceId: (grant: T) => string,
): Grants {
  const grouped: Grants = new Map()
  for (const grant of grants) {
    const id = resourceId(grant)
    const permissions = grouped.get(id)
    if (permissions) permissions.push(grant.permissionKind)
    else grouped.set(id, [grant.permissionKind])
  }
  return grouped
}

type CreateUserForm = {
  displayName: string
  email: string
  login: string
  password: string
  role: SystemRole
}

const EMPTY_USER_FORM: CreateUserForm = {
  displayName: '',
  email: '',
  login: '',
  password: '',
  role: 'viewer',
}

function initials(displayName: string): string {
  return displayName
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((part) => part[0]?.toUpperCase() ?? '')
    .join('')
}

function accountHandle(user: UserResponse) {
  return user.authProviderKind === 'local' ? user.login : user.email.trim() || user.displayName
}

function accountDetails(user: UserResponse) {
  const seen = new Set([user.displayName.trim().toLowerCase()])
  return [accountHandle(user), user.email]
    .filter((value) => {
      const key = value.trim().toLowerCase()
      if (!key || seen.has(key)) return false
      seen.add(key)
      return true
    })
    .join(' · ')
}

function useRoleOptions() {
  const { t } = useTranslation()
  return ROLES.map((value) => ({ value, label: t(`admin.users.roles.${value}`) }))
}

type WorkspaceLibraries = Readonly<{
  complete: boolean
  items: CatalogLibraryResponse[]
  workspaceId: string
}>

function ManageAccessDialog({
  user,
  onClose,
}: Readonly<{ user: UserResponse; onClose: () => void }>) {
  const { t } = useTranslation()
  const { setUserAccess } = useUserMutations()
  const [draft, setDraft] = useState<AccessDraft | null>(null)
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  const [searchExpansion, setSearchExpansion] = useState<Record<string, boolean>>({})
  const [resourceSearch, setResourceSearch] = useState('')
  const resourceSearchRef = useRef<HTMLInputElement>(null)
  const [stale, setStale] = useState(false)
  const workspacesQuery = useQuery(queries.listCatalogWorkspacesOptions())
  const workspaces = workspacesQuery.data ?? []
  const librariesQuery = useQuery({
    queryKey: ['admin', 'user-access-libraries', workspaces.map((workspace) => workspace.id)],
    enabled: workspacesQuery.isSuccess,
    queryFn: async (): Promise<WorkspaceLibraries[]> =>
      Promise.all(
        workspaces.map(async (workspace) => {
          const items: CatalogLibraryResponse[] = []
          let offset = 0
          let totalCount: number
          do {
            const response = await Catalog.listCatalogLibraries({
              path: { workspaceId: workspace.id },
              query: { limit: LIBRARY_PAGE_SIZE, offset },
              throwOnError: true,
            })
            const page = response.data
            items.push(...page.items)
            totalCount = page.totalCount
            offset += page.items.length
            if (page.items.length === 0) break
          } while (offset < totalCount)
          return {
            workspaceId: workspace.id,
            items,
            complete: items.length >= totalCount,
          }
        }),
      ),
  })
  const accessQuery = useQuery(userAccessOptions(user.principalId))

  const access = accessQuery.data?.access
  const etag = accessQuery.data?.etag
  // The ETag hashes the grants and can return to its original value.
  if (!stale && draft && draft.etag !== etag) setStale(true)
  const original = useMemo(
    () => ({
      workspaces: grantsByResource(access?.workspaces ?? [], (grant) => grant.workspaceId),
      libraries: grantsByResource(access?.libraries ?? [], (grant) => grant.libraryId),
    }),
    [access],
  )

  const librariesByWorkspace = useMemo(
    () => new Map((librariesQuery.data ?? []).map((entry) => [entry.workspaceId, entry] as const)),
    [librariesQuery.data],
  )
  const query = resourceSearch.trim().toLocaleLowerCase()
  const resources = workspaces.flatMap((workspace) => {
    const group = librariesByWorkspace.get(workspace.id)
    const all = group?.items ?? []
    const matches = query
      ? all.filter((library) => library.displayName.toLocaleLowerCase().includes(query))
      : all
    if (!matches.length && !workspace.displayName.toLocaleLowerCase().includes(query)) return []
    const open = query
      ? (searchExpansion[workspace.id] ?? matches.length > 0)
      : !!expanded[workspace.id]
    return [
      {
        workspace,
        open,
        items: matches.length ? matches : all,
        total: group?.complete ? all.length : null,
      },
    ]
  })
  const incompleteLibraryLoad = (librariesQuery.data ?? []).some((entry) => !entry.complete)
  const isLoading = workspacesQuery.isLoading || accessQuery.isLoading || librariesQuery.isLoading
  const accessUnavailable =
    accessQuery.isError ||
    (accessQuery.isSuccess && (!etag || access?.principalId !== user.principalId))
  const accessPhase = screenPhase({
    loading: isLoading,
    failed: workspacesQuery.isError || accessUnavailable || librariesQuery.isError,
    empty: workspaces.length === 0,
  })
  const catalogReady =
    workspacesQuery.isSuccess &&
    librariesQuery.isSuccess &&
    !workspacesQuery.isFetching &&
    !librariesQuery.isFetching &&
    !incompleteLibraryLoad
  const remainingEdits = useMemo(() => {
    if (!draft || !catalogReady || stale) return null
    const workspaces = new Map([...draft.workspaces].filter(([id]) => librariesByWorkspace.has(id)))
    const libraries: Grants = new Map()
    if (draft.libraries.size) {
      for (const group of librariesByWorkspace.values()) {
        for (const { id } of group.items) {
          const edit = draft.libraries.get(id)
          if (edit) libraries.set(id, edit)
        }
      }
    }
    if (workspaces.size === draft.workspaces.size && libraries.size === draft.libraries.size)
      return null
    return { etag: draft.etag, workspaces, libraries }
  }, [catalogReady, draft, librariesByWorkspace, stale])
  const canSave =
    accessPhase === 'ready' &&
    draft !== null &&
    catalogReady &&
    !remainingEdits &&
    !stale &&
    !accessQuery.isFetching &&
    !setUserAccess.isPending

  const permissionField = (scope: 'workspaces' | 'libraries', id: string, label: string) => {
    const choices: readonly AccessPermission[] =
      scope === 'workspaces' ? WORKSPACE_PERMISSIONS : LIBRARY_PERMISSIONS
    const saved = original[scope].get(id) ?? []
    const initial = !saved.length
      ? 'none'
      : (choices.find((value) => saved.length === 1 && value === saved[0]) ?? 'current')
    const options: { value: AccessPermission | 'current'; label: string }[] = choices.map(
      (value) => ({ value, label: t(`admin.users.access.options.${value}`) }),
    )
    if (initial === 'current') {
      options.unshift({
        value: 'current',
        label: saved.map((kind) => t(`admin.permissionLabels.${kind}`)).join(', '),
      })
    }
    const edit = draft?.[scope].get(id)
    return (
      <Select
        aria-label={`${t('admin.users.access.permission')}: ${label}`}
        disabled={stale}
        pending={setUserAccess.isPending}
        value={edit ? (edit[0] ?? 'none') : initial}
        options={options}
        onValueChange={(permission) => {
          if (!etag || stale) return
          const next: AccessDraft = draft ?? { etag, workspaces: new Map(), libraries: new Map() }
          const changes = new Map(next[scope])
          if (permission === initial || permission === 'current') changes.delete(id)
          else changes.set(id, permission === 'none' ? [] : [permission])
          setDraft(nonemptyDraft({ ...next, [scope]: changes }))
        }}
      />
    )
  }

  const save = () => {
    if (!canSave) return
    const workspaceGrants = new Map([...original.workspaces, ...draft.workspaces])
    const libraryGrants = new Map([...original.libraries, ...draft.libraries])
    const body: SetUserAccessRequest = {
      workspaces: [...workspaceGrants].flatMap(([workspaceId, permissions]) =>
        permissions.map((permissionKind) => ({ workspaceId, permissionKind })),
      ),
      libraries: [...libraryGrants].flatMap(([libraryId, permissions]) =>
        permissions.map((permissionKind) => ({ libraryId, permissionKind })),
      ),
    }
    setUserAccess.mutate(
      { userId: user.principalId, body, etag: draft.etag },
      {
        onSuccess: () => {
          toast.success(t('admin.users.access.saved', { name: accountHandle(user) }))
          onClose()
        },
        onError: (error) => {
          if (errorStatus(error) === 409) {
            setStale(true)
            return
          }
          toast.error(errorMessage(error, t('admin.users.access.saveFailed')))
        },
      },
    )
  }

  return (
    <Modal
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
      title={t('admin.users.access.title', { name: accountHandle(user) })}
      description={t('admin.users.access.description')}
      wide
      footer={
        <>
          <Button onClick={onClose}>{t('common.cancel')}</Button>
          <Button variant="default" disabled={!canSave} onClick={save}>
            {setUserAccess.isPending ? t('admin.saving') : t('common.save')}
          </Button>
        </>
      }
    >
      {accessPhase === 'loading' && <LoadingState label={t('admin.users.access.loading')} />}
      {accessPhase === 'error' && (
        <ErrorState
          title={t('admin.users.access.loadFailed')}
          retrying={
            workspacesQuery.isFetching || accessQuery.isFetching || librariesQuery.isFetching
          }
          onRetry={() => {
            if (workspacesQuery.isError) void workspacesQuery.refetch()
            if (accessUnavailable) void accessQuery.refetch()
            if (librariesQuery.isError) void librariesQuery.refetch()
          }}
        />
      )}
      {accessPhase === 'empty' && <output>{t('shell.noWorkspace')}</output>}
      {accessPhase === 'ready' && remainingEdits && (
        <ActionGroup className="inline-alert" role="alert">
          <span>{t('admin.users.access.resourcesMissing')}</span>
          <Button
            size="sm"
            onClick={() => {
              setDraft(nonemptyDraft(remainingEdits))
              resourceSearchRef.current?.focus()
            }}
          >
            {t('admin.users.access.discardMissing')}
          </Button>
        </ActionGroup>
      )}
      {accessPhase === 'ready' && incompleteLibraryLoad && (
        <ActionGroup className="inline-alert" role="alert">
          <span>{t('admin.users.access.incompleteLibraries')}</span>
          <Button
            size="sm"
            disabled={librariesQuery.isFetching}
            aria-busy={librariesQuery.isFetching}
            onClick={() => void librariesQuery.refetch()}
          >
            {t('common.tryAgain')}
          </Button>
        </ActionGroup>
      )}
      {accessPhase === 'ready' && stale && (
        <ActionGroup className="inline-alert" role="alert">
          <span>{t('admin.users.access.stale')}</span>
          <Button
            size="sm"
            onClick={() => {
              setDraft(null)
              setStale(false)
              void accessQuery.refetch()
            }}
          >
            {t('admin.users.access.reload')}
          </Button>
        </ActionGroup>
      )}
      {accessPhase === 'ready' && (
        <div className="access-matrix">
          <SearchBox
            ref={resourceSearchRef}
            value={resourceSearch}
            onChange={(value) => {
              setResourceSearch(value)
              setSearchExpansion({})
            }}
            placeholder={t('admin.users.access.searchPlaceholder')}
          />
          {resources.length === 0 ? (
            <output>{t('common.noMatches')}</output>
          ) : (
            <header>
              <span>{t('admin.users.access.resource')}</span>
              <span>{t('admin.users.access.permission')}</span>
            </header>
          )}
          {resources.map(({ workspace, items, open, total }) => {
            const countId = `access-libraries-${workspace.id}`
            const toggle = query ? setSearchExpansion : setExpanded
            return (
              <div key={workspace.id}>
                <div className="access-resource-row">
                  {items.length === 0 ? (
                    <strong>{workspace.displayName}</strong>
                  ) : (
                    <button
                      type="button"
                      className="access-resource-toggle"
                      aria-label={workspace.displayName}
                      aria-describedby={total === null ? undefined : countId}
                      aria-expanded={open}
                      onClick={() => toggle((current) => ({ ...current, [workspace.id]: !open }))}
                    >
                      {open ? (
                        <ChevronDown size={15} aria-hidden="true" />
                      ) : (
                        <ChevronRight size={15} aria-hidden="true" />
                      )}
                      <strong>{workspace.displayName}</strong>
                      {total !== null && (
                        <small id={countId}>
                          {items.length < total
                            ? t('admin.users.access.matches', { shown: items.length, total })
                            : t('admin.users.access.libraries', { total })}
                        </small>
                      )}
                    </button>
                  )}
                  {permissionField('workspaces', workspace.id, workspace.displayName)}
                </div>
                {open &&
                  items.map((library) => (
                    <div
                      className="access-resource-row access-resource-row--library"
                      key={library.id}
                    >
                      <span>{library.displayName}</span>
                      {permissionField(
                        'libraries',
                        library.id,
                        `${workspace.displayName} / ${library.displayName}`,
                      )}
                    </div>
                  ))}
              </div>
            )
          })}
        </div>
      )}
    </Modal>
  )
}

function CreateUserDialog({
  open,
  onOpenChange,
}: Readonly<{ open: boolean; onOpenChange: (open: boolean) => void }>) {
  const { t } = useTranslation()
  const roles = useRoleOptions()
  const { createUser } = useUserMutations()
  const login = useRef<HTMLInputElement>(null)
  const [form, setForm] = useState<CreateUserForm>(EMPTY_USER_FORM)
  const loginValid = /^[a-z0-9._-]+$/.test(form.login)
  const emailValid = /^[^\s@]+@[^\s@.]+(?:\.[^\s@.]+)+$/.test(form.email)
  const valid =
    loginValid && emailValid && Boolean(form.displayName.trim()) && form.password.length >= 8

  const close = (nextOpen: boolean) => {
    if (!nextOpen) setForm(EMPTY_USER_FORM)
    onOpenChange(nextOpen)
  }

  const create = () => {
    if (!valid) return
    createUser.mutate(
      {
        body: {
          ...form,
          displayName: form.displayName.trim(),
          email: form.email.trim(),
          login: form.login.trim(),
        },
      },
      {
        onSuccess: (created) => {
          toast.success(t('admin.users.created', { login: created.login }))
          close(false)
        },
        onError: (error) => toast.error(errorMessage(error, t('admin.users.createFailed'))),
      },
    )
  }

  return (
    <Modal
      open={open}
      onOpenChange={close}
      initialFocus={login}
      title={t('admin.users.createUserTitle')}
      footer={
        <>
          <Button onClick={() => close(false)}>{t('common.cancel')}</Button>
          <Button variant="default" disabled={!valid || createUser.isPending} onClick={create}>
            {createUser.isPending ? t('admin.creating') : t('common.create')}
          </Button>
        </>
      }
    >
      <div className="field-grid items-start">
        <TextField
          ref={login}
          required
          label={t('admin.users.loginLabel')}
          value={form.login}
          autoComplete="off"
          error={form.login && !loginValid && t('admin.users.loginInvalid')}
          onChange={(event) => setForm((current) => ({ ...current, login: event.target.value }))}
        />
        <Field label={t('common.role')}>
          {(control) => (
            <Select
              {...control}
              value={form.role}
              options={roles}
              onValueChange={(role) => setForm((current) => ({ ...current, role }))}
            />
          )}
        </Field>
        <TextField
          required
          type="email"
          label={t('admin.users.emailLabel')}
          value={form.email}
          error={form.email && !emailValid && t('login.emailInvalid')}
          onChange={(event) => setForm((current) => ({ ...current, email: event.target.value }))}
        />
        <TextField
          required
          label={t('admin.users.displayNameLabel')}
          value={form.displayName}
          onChange={(event) =>
            setForm((current) => ({ ...current, displayName: event.target.value }))
          }
        />
        <TextField
          required
          fieldClassName="field--wide"
          type="password"
          autoComplete="new-password"
          minLength={8}
          label={t('admin.users.passwordLabel')}
          description={t('login.passwordMin')}
          value={form.password}
          onChange={(event) => setForm((current) => ({ ...current, password: event.target.value }))}
        />
      </div>
    </Modal>
  )
}

export default function UsersAdmin() {
  const { t } = useTranslation()
  const roles = useRoleOptions()
  const adminBreadcrumb = useAdminBreadcrumb()
  const { user: currentUser } = useApp()
  const { deleteUser, patchUser } = useUserMutations()
  const [createOpen, setCreateOpen] = useState(false)
  const [accessUser, setAccessUser] = useState<UserResponse | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<UserResponse | null>(null)
  const cancelDelete = useRef<HTMLButtonElement>(null)
  const createRef = useRef<HTMLButtonElement>(null)
  const [search, setSearch] = useState('')
  const searchRef = useRef<HTMLInputElement>(null)
  const [roleFilter, setRoleFilter] = useState<SystemRole | 'all'>('all')
  const usersQuery = useQuery(queries.listIamUsersOptions())
  const usersPhase = screenPhase({ loading: usersQuery.isLoading, failed: usersQuery.isError })
  const users = useMemo(() => usersQuery.data ?? [], [usersQuery.data])
  const filtered = useMemo(() => {
    const needle = search.trim().toLowerCase()
    return users.filter((entry) => {
      if (roleFilter !== 'all' && entry.role !== roleFilter) return false
      return (
        !needle ||
        [entry.displayName, accountHandle(entry), entry.email].some((value) =>
          value.toLowerCase().includes(needle),
        )
      )
    })
  }, [roleFilter, search, users])

  const showLastAdminError = () => toast.error(t('admin.lastAdmin'))
  const changeRole = (entry: UserResponse, role: SystemRole) => {
    if (entry.principalId === currentUser?.id) return
    patchUser.mutate(
      { path: { userId: entry.principalId }, body: { role } },
      {
        onSuccess: () =>
          toast.success(t('admin.users.roleChanged', { login: accountHandle(entry) })),
        onError: (error) =>
          errorStatus(error) === 409
            ? showLastAdminError()
            : toast.error(errorMessage(error, t('admin.users.roleChangeFailed'))),
      },
    )
  }

  const confirmDelete = () => {
    if (!deleteTarget || deleteTarget.principalId === currentUser?.id) return
    deleteUser.mutate(
      { path: { userId: deleteTarget.principalId } },
      {
        onSuccess: () => {
          toast.success(t('admin.users.deleted', { login: accountHandle(deleteTarget) }))
          setDeleteTarget(null)
        },
        onError: (error) =>
          errorStatus(error) === 409
            ? showLastAdminError()
            : toast.error(errorMessage(error, t('admin.users.deleteFailed'))),
      },
    )
  }

  return (
    <>
      <PageHeader
        eyebrow={adminBreadcrumb}
        title={t('admin.usersTitle')}
        actions={
          <Button ref={createRef} variant="default" onClick={() => setCreateOpen(true)}>
            <Plus size={15} />
            {t('common.create')}
          </Button>
        }
      />
      {usersPhase === 'loading' && <LoadingState />}
      {usersPhase === 'error' && (
        <ErrorState
          title={t('admin.users.loadFailed')}
          onRetry={() => void usersQuery.refetch()}
          retrying={usersQuery.isFetching}
        />
      )}
      {usersPhase === 'ready' && users.length === 0 && (
        <NoticeState
          icon={<UserRound size={26} aria-hidden="true" />}
          title={t('admin.users.empty')}
          description={t('admin.users.createUserDesc')}
        />
      )}
      {usersPhase === 'ready' && users.length > 0 && (
        <>
          <div className="toolbar">
            <SearchBox
              ref={searchRef}
              value={search}
              onChange={setSearch}
              placeholder={t('admin.users.searchPlaceholder')}
            />
            <Select<SystemRole | 'all'>
              aria-label={t('common.role')}
              value={roleFilter}
              options={[{ value: 'all', label: t('admin.users.allRoles') }, ...roles]}
              onValueChange={setRoleFilter}
            />
          </div>
          {filtered.length === 0 ? (
            <NoticeState
              icon={<SearchX size={26} aria-hidden="true" />}
              title={t('common.noMatches')}
              action={
                <Button
                  onClick={() => {
                    setSearch('')
                    setRoleFilter('all')
                    searchRef.current?.focus()
                  }}
                >
                  {t('dataGrid.clearFilters')}
                </Button>
              }
            />
          ) : (
            <Panel className="user-list">
              {filtered.map((entry) => {
                const isCurrentUser = entry.principalId === currentUser?.id
                const lockHintId = `user-lock-${entry.principalId}`
                const details = accountDetails(entry)
                const handle = accountHandle(entry)
                return (
                  <article
                    key={entry.principalId}
                    aria-label={details ? `${entry.displayName} · ${details}` : entry.displayName}
                  >
                    <span className="user-avatar" aria-hidden="true">
                      {initials(entry.displayName)}
                    </span>
                    <div>
                      <strong>
                        {entry.displayName}
                        {isCurrentUser && <Badge tone="ready">{t('admin.thisIsYou')}</Badge>}
                      </strong>
                      {details && <small>{details}</small>}
                      {isCurrentUser && (
                        <small className="field-hint" id={lockHintId}>
                          {t('admin.users.ownAccountLocked')}
                        </small>
                      )}
                    </div>
                    <ActionGroup role="group" aria-label={handle}>
                      <Select
                        aria-label={`${t('admin.users.changeRole')}: ${handle}`}
                        aria-describedby={isCurrentUser ? lockHintId : undefined}
                        value={entry.role}
                        disabled={isCurrentUser}
                        pending={patchUser.isPending}
                        options={roles}
                        onValueChange={(role) => changeRole(entry, role)}
                      />
                      <Button
                        aria-label={`${t('admin.manageAccess')}: ${handle}`}
                        onClick={() => setAccessUser(entry)}
                      >
                        <UserCog aria-hidden="true" />
                        {t('admin.manageAccess')}
                      </Button>
                      <IconButton
                        label={`${t('common.delete')}: ${handle}`}
                        aria-describedby={isCurrentUser ? lockHintId : undefined}
                        disabled={deleteUser.isPending || isCurrentUser}
                        onClick={() => setDeleteTarget(entry)}
                      >
                        <Trash2 aria-hidden="true" />
                      </IconButton>
                    </ActionGroup>
                  </article>
                )
              })}
            </Panel>
          )}
        </>
      )}
      <CreateUserDialog open={createOpen} onOpenChange={setCreateOpen} />
      {accessUser && <ManageAccessDialog user={accessUser} onClose={() => setAccessUser(null)} />}
      <Modal
        open={deleteTarget !== null}
        initialFocus={cancelDelete}
        fallbackFocus={() => searchRef.current ?? createRef.current}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null)
        }}
        title={t('admin.users.deleteTitle')}
        description={t('admin.users.deleteDescription', {
          login: deleteTarget ? accountHandle(deleteTarget) : '',
        })}
        footer={
          <>
            <Button ref={cancelDelete} onClick={() => setDeleteTarget(null)}>
              {t('common.cancel')}
            </Button>
            <Button variant="destructive" disabled={deleteUser.isPending} onClick={confirmDelete}>
              {t('common.delete')}
            </Button>
          </>
        }
      />
    </>
  )
}
