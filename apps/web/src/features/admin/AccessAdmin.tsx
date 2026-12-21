import { getBranding } from '@/app/branding'
import { CheckboxGroup, Field, Select, TextField } from '@/components/ui'
import { useQuery } from '@tanstack/react-query'
import type { TFunction } from 'i18next'
import { Eye, EyeOff, KeyRound, Plus, Trash2 } from 'lucide-react'
import { useCallback, useId, useMemo, useRef, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { queries } from '@/shared/api'
import type { IamPermissionKind, TokenResponse } from '@/shared/api/generated'
import { useApp } from '@/shared/contexts/app-context'
import { DataGrid, GridRowOpen, useDataGridState, type GridColumn } from '@/shared/data-grid'
import { formatDate, formatRelative } from '@/shared/format'
import { tokenStatusLabel } from '@/shared/lib/enumLabels'
import type { APIToken } from '@/shared/types'
import {
  Badge,
  Button,
  ConfirmDialog,
  CopyButton,
  Drawer,
  ErrorState,
  IconButton,
  LoadingState,
  Modal,
  PageHeader,
} from '@/shared/ui'
import { useAccessMutations } from './api/access'
import { useLibraryPicker } from './api/useLibraryPicker'
import {
  dateInputFromExpiresAt,
  expiresAtFromDateInput,
  mapAdminToken,
  permissionsForScope,
  type TokenExpiry,
  type TokenScope,
} from './model/accessModel'
import { buildMintTokenRequest } from './model/tokenMint'
import { useAdminBreadcrumb } from './useAdminBreadcrumb'

type MintForm = {
  expiry: TokenExpiry
  label: string
  libraryIds: string[]
  permissions: IamPermissionKind[]
  scope: TokenScope
  workspaceId: string
}

const EMPTY_MINT_FORM: MintForm = {
  expiry: '90',
  label: '',
  libraryIds: [],
  permissions: [],
  scope: 'workspace',
  workspaceId: '',
}

const tokenRowId = (token: APIToken) => token.id

function statusTone(status: APIToken['status']): string {
  if (status === 'active') return 'active'
  if (status === 'expired') return 'warning'
  return 'revoked'
}

function tokenScopeLabel(token: APIToken, t: TFunction): string {
  if (token.scope.kind === 'system') return t('admin.system')
  if (token.scope.kind === 'workspace') {
    return token.scope.workspace
      ? `${t('common.workspace')} · ${token.scope.workspace.displayName}`
      : t('common.workspace')
  }
  const names = token.scope.libraries.map((library) => library.displayName).join(', ')
  return names ? `${t('common.library')} · ${names}` : t('common.library')
}

/**
 * What the token table indexes for a date column: the ISO value the API stored
 * *and* the date the operator sees, so either one finds the row. A null date is
 * searched as its displayed "Never", never as the string "null".
 */
function dateSearchText(raw: string | undefined, display: string): string {
  return raw ? `${raw} ${display}` : display
}

function TokenInspector({
  tokenId,
  title,
  onClose,
  fallbackFocus,
}: Readonly<{
  tokenId: string
  title: string
  onClose: () => void
  fallbackFocus: () => HTMLElement | null
}>) {
  const { t } = useTranslation()
  const { patchToken, deleteToken } = useAccessMutations()
  const formId = useId()
  const tokenQuery = useQuery({
    ...queries.getIamTokenOptions({ path: { tokenId } }),
    select: mapAdminToken,
    refetchOnMount: 'always',
    refetchOnWindowFocus: false,
  })
  const token =
    tokenQuery.isSuccess && tokenQuery.isFetchedAfterMount && tokenQuery.data.id === tokenId
      ? tokenQuery.data
      : undefined
  const [draft, setDraft] = useState<{ label: string; expiresAt: string } | null>(null)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const revokeRef = useRef<HTMLButtonElement>(null)
  const currentExpiry = dateInputFromExpiresAt(token?.expiresAt)
  const label = draft?.label ?? token?.label ?? ''
  const expiresAt = draft?.expiresAt ?? currentExpiry
  const canSave = Boolean(
    token && label.trim() && (label.trim() !== token.label || expiresAt !== currentExpiry),
  )
  const pending = patchToken.isPending || deleteToken.isPending
  const blocked = pending || confirmDelete

  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!token || !canSave || blocked) return
    patchToken.mutate(
      {
        path: { tokenId },
        body: {
          label: label.trim(),
          expiresAt:
            expiresAt === currentExpiry
              ? (token.expiresAt ?? null)
              : expiresAtFromDateInput(expiresAt),
        },
      },
      {
        onSuccess: () => {
          setDraft(null)
          toast.success(t('admin.access.tokenUpdated'))
        },
        onError: () => toast.error(t('admin.access.tokenUpdateFailed')),
      },
    )
  }

  return (
    <Drawer
      open
      fallbackFocus={fallbackFocus}
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
      onEscapeKeyDown={(event) => {
        if (!confirmDelete) return
        event.preventDefault()
        if (!pending) setConfirmDelete(false)
      }}
      title={token?.label ?? title}
      description={token ? <code>{token.tokenPrefix}</code> : undefined}
      footer={
        token && (
          <>
            <Button
              ref={revokeRef}
              className="me-auto"
              disabled={blocked}
              onClick={() => {
                deleteToken.reset()
                setConfirmDelete(true)
              }}
            >
              <Trash2 size={15} aria-hidden="true" />
              {t('admin.revokeDelete')}
            </Button>
            <Button type="submit" form={formId} variant="default" disabled={!canSave || blocked}>
              {patchToken.isPending ? t('admin.saving') : t('common.save')}
            </Button>
          </>
        )
      }
    >
      {tokenQuery.isLoading || (!tokenQuery.isFetchedAfterMount && tokenQuery.isFetching) ? (
        <LoadingState />
      ) : !token ? (
        <ErrorState
          title={t('admin.access.detailLoadFailed')}
          onRetry={() => void tokenQuery.refetch()}
          retrying={tokenQuery.isFetching}
        />
      ) : (
        <>
          <dl className="detail-facts">
            <div>
              <dt>{t('common.status')}</dt>
              <dd>
                <Badge tone={statusTone(token.status)}>{tokenStatusLabel(token.status, t)}</Badge>
              </dd>
            </div>
            <div>
              <dt>{t('common.scope')}</dt>
              <dd>{tokenScopeLabel(token, t)}</dd>
            </div>
            <div>
              <dt>{t('admin.issuedBy')}</dt>
              <dd>{token.issuedBy?.displayLabel ?? t('admin.system')}</dd>
            </div>
            <div>
              <dt>{t('admin.access.tokenId')}</dt>
              <dd>
                <code>{token.id}</code>
              </dd>
            </div>
          </dl>
          <form id={formId} className="drawer-form" onSubmit={save}>
            <TextField
              label={t('admin.label')}
              value={label}
              required
              disabled={blocked}
              onChange={(event) => setDraft({ label: event.target.value, expiresAt })}
            />
            <TextField
              label={t('admin.expires')}
              type="date"
              value={expiresAt}
              disabled={blocked}
              onChange={(event) => setDraft({ label, expiresAt: event.target.value })}
            />
          </form>
          {confirmDelete && (
            <ConfirmDialog
              label={t('admin.access.deleteTitle')}
              action={t('admin.revokeDelete')}
              description={t('admin.access.deleteDescription', { label: token.label })}
              pending={deleteToken.isPending}
              error={deleteToken.isError ? t('admin.deleteTokenFailed') : undefined}
              fallbackFocus={() => revokeRef.current}
              onClose={() => setConfirmDelete(false)}
              onConfirm={() =>
                deleteToken.mutate(
                  { path: { tokenId } },
                  {
                    onSuccess: () => {
                      toast.success(t('admin.access.tokenDeleted'))
                      onClose()
                    },
                  },
                )
              }
            />
          )}
        </>
      )}
    </Drawer>
  )
}

function MintTokenReveal({
  plaintext,
  showToken,
  onToggle,
}: Readonly<{
  plaintext: string
  showToken: boolean
  onToggle: () => void
}>) {
  const { t } = useTranslation()
  return (
    <div className="token-reveal">
      <code>{showToken ? plaintext : '••••••••••••'}</code>
      <IconButton
        label={showToken ? t('admin.access.hideToken') : t('admin.access.showToken')}
        onClick={onToggle}
      >
        {showToken ? <EyeOff size={15} /> : <Eye size={15} />}
      </IconButton>
      <CopyButton value={plaintext} iconOnly />
    </div>
  )
}

function MintTokenLibrarySection({
  selectedWorkspaceId,
  libraryIds,
  missingLibrary,
  picker,
  onChange,
}: Readonly<{
  selectedWorkspaceId: string
  libraryIds: string[]
  missingLibrary: boolean
  picker: ReturnType<typeof useLibraryPicker>
  onChange: (libraryIds: string[]) => void
}>) {
  const { t } = useTranslation()
  if (picker.failed) {
    return (
      <div className="field--wide">
        <ErrorState
          title={t('admin.libraries.loadFailed')}
          onRetry={() => void picker.query.refetch()}
          retrying={picker.query.isFetching}
        />
      </div>
    )
  }
  if (!picker.complete) {
    return (
      <div className="field--wide">
        <LoadingState />
      </div>
    )
  }
  return (
    <div className="field--wide">
      {picker.options.length === 0 ? (
        <output>{t('shell.noLibraries')}</output>
      ) : (
        <CheckboxGroup
          key={selectedWorkspaceId}
          label={t('admin.tokenLibraries')}
          required
          value={libraryIds}
          options={picker.options}
          searchPlaceholder={picker.options.length > 8 ? t('shell.searchLibraries') : undefined}
          onValueChange={onChange}
        />
      )}
      {missingLibrary && (
        <div role="alert" className="inline-alert">
          {t('admin.access.libraryUnavailable')}
          <Button size="sm" onClick={() => onChange([])}>
            {t('admin.access.resetLibraries')}
          </Button>
        </div>
      )}
    </div>
  )
}

function mintFormMissingKey(form: MintForm, libraryScope: boolean): string | null {
  if (!form.label.trim()) return 'admin.access.labelRequired'
  if (libraryScope && !form.libraryIds.length) return 'admin.access.libraryRequired'
  if (!form.permissions.length) return 'admin.access.permissionRequired'
  return null
}

function MintTokenDialogFooter({
  canMint,
  hintId,
  missing,
  onClose,
  onMint,
  pending,
  plaintext,
  selectionReady,
}: Readonly<{
  canMint: boolean
  hintId: string
  missing: string | null
  onClose: () => void
  onMint: () => void
  pending: boolean
  plaintext: string | null
  selectionReady: boolean
}>) {
  const { t } = useTranslation()
  if (plaintext) {
    return (
      <Button autoFocus variant="default" onClick={onClose}>
        {t('admin.done')}
      </Button>
    )
  }
  const showHint = selectionReady && missing !== null
  return (
    <>
      {showHint && (
        <span id={hintId} role="status" className="me-auto text-sm text-muted-foreground">
          {t(missing)}
        </span>
      )}
      <Button disabled={pending} onClick={onClose}>
        {t('common.cancel')}
      </Button>
      <Button
        variant="default"
        aria-describedby={showHint ? hintId : undefined}
        disabled={!canMint || pending}
        onClick={onMint}
      >
        {pending ? t('admin.creating') : t('admin.mint')}
      </Button>
    </>
  )
}

function MintTokenWorkspaceField({
  isError,
  isFetching,
  isPending,
  onRetry,
  onSelectWorkspace,
  selectedWorkspaceId,
  workspaces,
}: Readonly<{
  isError: boolean
  isFetching: boolean
  isPending: boolean
  onRetry: () => void
  onSelectWorkspace: (workspaceId: string) => void
  selectedWorkspaceId: string
  workspaces: ReadonlyArray<{ id: string; displayName: string }>
}>) {
  const { t } = useTranslation()
  if (isError) {
    return (
      <ErrorState
        title={t('admin.libraries.create.workspacesFailed')}
        onRetry={onRetry}
        retrying={isFetching}
      />
    )
  }
  let placeholder = t('shell.noWorkspace')
  if (isPending) {
    placeholder = t('common.loading')
  } else if (workspaces.length) {
    placeholder = t('admin.libraries.create.workspacePlaceholder')
  }
  return (
    <Field label={t('common.workspace')} required>
      {(control) => (
        <Select
          {...control}
          value={selectedWorkspaceId}
          disabled={!workspaces.length}
          pending={isFetching}
          placeholder={placeholder}
          options={workspaces.map(({ id, displayName }) => ({
            value: id,
            label: displayName,
          }))}
          onValueChange={onSelectWorkspace}
        />
      )}
    </Field>
  )
}

function MintTokenDialog({ onClose }: Readonly<{ onClose: () => void }>) {
  const { t } = useTranslation()
  const { activeWorkspace } = useApp()
  const { mintToken } = useAccessMutations()
  const label = useRef<HTMLInputElement>(null)
  const hintId = useId()
  const [form, setForm] = useState<MintForm>({
    ...EMPTY_MINT_FORM,
    workspaceId: activeWorkspace?.id ?? '',
  })
  const [plaintext, setPlaintext] = useState<string | null>(null)
  const [showToken, setShowToken] = useState(true)
  const workspacesQuery = useQuery({
    ...queries.listCatalogWorkspacesOptions(),
    enabled: !plaintext,
    refetchOnMount: 'always',
  })
  const workspaces = workspacesQuery.data ?? []
  const selectedWorkspaceId = workspaces.find(({ id }) => id === form.workspaceId)?.id ?? ''
  const workspaceReady =
    workspacesQuery.isSuccess && !workspacesQuery.isFetching && !!selectedWorkspaceId
  const libraryScope = form.scope === 'library'
  const picker = useLibraryPicker(selectedWorkspaceId, !plaintext && libraryScope && workspaceReady)
  const availablePermissions = permissionsForScope(form.scope)
  const missingLibrary = form.libraryIds.some(
    (id) => !picker.options.some(({ value }) => value === id),
  )
  const selectionReady = workspaceReady && (!libraryScope || (picker.ready && !missingLibrary))
  const missing = mintFormMissingKey(form, libraryScope)
  const canMint = selectionReady && !missing

  const mint = () => {
    if (!canMint || mintToken.isPending) return
    const request = buildMintTokenRequest({
      label: form.label,
      expiryDays: form.expiry,
      scope: form.scope,
      workspaceId: selectedWorkspaceId,
      libraryIds: form.libraryIds,
      permissionKinds: form.permissions,
    })
    mintToken.mutate(
      { body: request },
      {
        onSuccess: (result) => {
          setPlaintext(result.token)
        },
        onError: () => toast.error(t('admin.createTokenFailed')),
      },
    )
  }

  return (
    <Modal
      open
      onOpenChange={onClose}
      dismissible={!mintToken.isPending}
      initialFocus={label}
      title={plaintext ? t('admin.tokenCreated') : t('admin.mint')}
      description={
        plaintext
          ? t('admin.access.plaintextWarning', { productName: getBranding().displayName })
          : undefined
      }
      wide
      footer={
        <MintTokenDialogFooter
          canMint={canMint}
          hintId={hintId}
          missing={missing}
          onClose={onClose}
          onMint={mint}
          pending={mintToken.isPending}
          plaintext={plaintext}
          selectionReady={selectionReady}
        />
      }
    >
      {plaintext ? (
        <MintTokenReveal
          plaintext={plaintext}
          showToken={showToken}
          onToggle={() => setShowToken((current) => !current)}
        />
      ) : (
        <div className="field-grid" inert={mintToken.isPending}>
          <TextField
            ref={label}
            label={t('admin.tokenLabel')}
            value={form.label}
            required
            onChange={(event) => setForm({ ...form, label: event.target.value })}
          />
          <Field label={t('admin.tokenExpiry')}>
            {(control) => (
              <Select<TokenExpiry>
                {...control}
                value={form.expiry}
                options={[
                  { value: '30', label: t('admin.tokenExpiry30') },
                  { value: '90', label: t('admin.tokenExpiry90') },
                  { value: '365', label: t('admin.tokenExpiry365') },
                  { value: 'never', label: t('admin.never') },
                ]}
                onValueChange={(expiry) => setForm({ ...form, expiry })}
              />
            )}
          </Field>
          <MintTokenWorkspaceField
            isError={workspacesQuery.isError}
            isFetching={workspacesQuery.isFetching}
            isPending={workspacesQuery.isPending}
            onRetry={() => void workspacesQuery.refetch()}
            onSelectWorkspace={(workspaceId) => setForm({ ...form, workspaceId, libraryIds: [] })}
            selectedWorkspaceId={selectedWorkspaceId}
            workspaces={workspaces}
          />
          <Field label={t('common.scope')}>
            {(control) => (
              <Select<TokenScope>
                {...control}
                value={form.scope}
                options={[
                  { value: 'workspace', label: t('common.workspace') },
                  { value: 'library', label: t('common.library') },
                ]}
                onValueChange={(scope) =>
                  setForm({
                    ...form,
                    scope,
                    libraryIds: [],
                    permissions: form.permissions.filter((permission) =>
                      permissionsForScope(scope).includes(permission),
                    ),
                  })
                }
              />
            )}
          </Field>
          {libraryScope && selectedWorkspaceId && workspacesQuery.isSuccess && (
            <MintTokenLibrarySection
              selectedWorkspaceId={selectedWorkspaceId}
              libraryIds={form.libraryIds}
              missingLibrary={missingLibrary}
              picker={picker}
              onChange={(libraryIds) => setForm({ ...form, libraryIds })}
            />
          )}
          <CheckboxGroup
            className="field--wide"
            label={t('admin.tokenPermissions')}
            required
            value={form.permissions}
            options={availablePermissions.map((value) => ({
              value,
              label: t(`admin.permissionLabels.${value}`),
            }))}
            onValueChange={(permissions) => setForm({ ...form, permissions })}
          />
        </div>
      )}
    </Modal>
  )
}

function useTokenColumns(onOpen: (token: APIToken) => void): GridColumn<APIToken>[] {
  const { t } = useTranslation()
  const { locale } = useApp()
  return useMemo(
    (): GridColumn<APIToken>[] => [
      {
        id: 'label',
        label: t('admin.tokenLabel'),
        value: (token) => token.label,
        searchText: (token) => `${token.label} ${token.tokenPrefix}`,
        cell: (token) => (
          <GridRowOpen label={token.label} onOpen={() => onOpen(token)}>
            <KeyRound size={15} aria-hidden="true" />
            <span className="cell-title">
              <strong>{token.label}</strong>
              <code>{token.tokenPrefix}</code>
            </span>
          </GridRowOpen>
        ),
      },
      {
        id: 'scope',
        label: t('common.scope'),
        value: (token) => tokenScopeLabel(token, t),
      },
      {
        id: 'status',
        label: t('common.status'),
        value: (token) => token.status,
        displayText: (token) => tokenStatusLabel(token.status, t),
        cell: (token) => (
          <Badge tone={statusTone(token.status)}>{tokenStatusLabel(token.status, t)}</Badge>
        ),
      },
      {
        id: 'issuedBy',
        label: t('admin.issuedBy'),
        value: (token) => token.issuedBy?.displayLabel ?? null,
        displayText: (token) => token.issuedBy?.displayLabel ?? t('admin.system'),
      },
      {
        id: 'expires',
        label: t('admin.expires'),
        align: 'end',
        value: (token) => (token.expiresAt ? new Date(token.expiresAt).getTime() : null),
        displayText: (token) =>
          token.expiresAt
            ? formatDate(token.expiresAt, locale, { dateStyle: 'medium' })
            : t('admin.never'),
        searchText: (token) =>
          dateSearchText(
            token.expiresAt,
            token.expiresAt
              ? formatDate(token.expiresAt, locale, { dateStyle: 'medium' })
              : t('admin.never'),
          ),
      },
      {
        id: 'lastUsed',
        label: t('admin.lastUsed'),
        align: 'end',
        value: (token) => (token.lastUsedAt ? new Date(token.lastUsedAt).getTime() : null),
        displayText: (token) =>
          token.lastUsedAt
            ? formatRelative(token.lastUsedAt, locale, t('common.justNow'))
            : t('admin.never'),
        searchText: (token) =>
          dateSearchText(
            token.lastUsedAt,
            token.lastUsedAt
              ? formatRelative(token.lastUsedAt, locale, t('common.justNow'))
              : t('admin.never'),
          ),
      },
    ],
    [t, locale, onOpen],
  )
}

export default function AccessAdmin() {
  const { t } = useTranslation()
  const adminBreadcrumb = useAdminBreadcrumb()
  const grid = useDataGridState()
  const [mintOpen, setMintOpen] = useState(false)
  const createRef = useRef<HTMLButtonElement>(null)
  const searchRef = useRef<HTMLInputElement>(null)
  const [selectedTokenId, setSelectedTokenId] = useState<string | null>(null)
  const tokensQuery = useQuery({
    ...queries.listIamTokensOptions(),
    select: (tokens: TokenResponse[]) => tokens.map((token) => mapAdminToken(token)),
  })
  const tokens = useMemo(() => tokensQuery.data ?? [], [tokensQuery.data])
  const openToken = useCallback((token: APIToken) => setSelectedTokenId(token.id), [])
  const columns = useTokenColumns(openToken)

  return (
    <div className="aicfg-readable-labels table-page">
      <PageHeader
        eyebrow={adminBreadcrumb}
        title={t('admin.accessTitle')}
        actions={
          <Button ref={createRef} variant="default" onClick={() => setMintOpen(true)}>
            <Plus size={15} />
            {t('admin.mint')}
          </Button>
        }
      />
      <DataGrid<APIToken>
        rows={tokens}
        rowId={tokenRowId}
        columns={columns}
        onOpenRow={openToken}
        state={grid.state}
        onStateChange={grid.setState}
        ariaLabel={t('admin.accessTitle')}
        searchPlaceholder={t('admin.tokenSearchPlaceholder')}
        searchRef={searchRef}
        emptyText={t('admin.noTokens')}
        noMatchText={t('common.noMatches')}
        pending={tokensQuery.isPending}
        {...(tokensQuery.isError
          ? {
              errorText: t('admin.loadTokensFailed'),
              onRetry: () => void tokensQuery.refetch(),
            }
          : {})}
      />
      {mintOpen && <MintTokenDialog onClose={() => setMintOpen(false)} />}
      {selectedTokenId && (
        <TokenInspector
          key={selectedTokenId}
          tokenId={selectedTokenId}
          fallbackFocus={() => searchRef.current ?? createRef.current}
          title={
            tokens.find((token) => token.id === selectedTokenId)?.label ?? t('admin.tokenLabel')
          }
          onClose={() => setSelectedTokenId(null)}
        />
      )}
    </div>
  )
}
