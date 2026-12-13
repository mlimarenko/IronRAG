import { Field, Input, Select } from '@/components/ui'
import { useId, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'

import { ApiError } from '@/shared/api/runtime'
import { useFormErrors } from '@/shared/hooks/useFormErrors'
import { Button, ErrorState, Modal } from '@/shared/ui'
import {
  type CreateLibraryInput,
  useLibraryWorkspaces,
} from '@/features/admin/libraries/api/useLibrariesAdmin'

type CreateLibraryDialogProps = {
  open: boolean
  onOpenChange: (open: boolean) => void
  defaultWorkspaceId: string | null
  onCreate: (input: CreateLibraryInput) => Promise<void>
}

export function CreateLibraryDialog({
  open,
  onOpenChange,
  defaultWorkspaceId,
  onCreate,
}: Readonly<CreateLibraryDialogProps>) {
  const { t } = useTranslation()
  const formId = useId()
  const { form, reportErrors } = useFormErrors()
  const workspacesQuery = useLibraryWorkspaces(open)
  const workspaces = workspacesQuery.data
  const [selectedWorkspaceId, setSelectedWorkspaceId] = useState<string | null>(null)
  const [name, setName] = useState('')
  const [nameError, setNameError] = useState<string | null>(null)
  const [workspaceError, setWorkspaceError] = useState<string | null>(null)
  const [submitError, setSubmitError] = useState<string | null>(null)
  const [pending, setPending] = useState(false)

  const defaultWorkspace =
    workspaces?.find((workspace) => workspace.id === defaultWorkspaceId) ??
    (workspaces?.length === 1 ? workspaces[0] : undefined)
  const workspaceId = selectedWorkspaceId ?? defaultWorkspace?.id ?? ''
  const workspaceAvailable = workspaces?.some((workspace) => workspace.id === workspaceId)
  const workspacesReady =
    !workspacesQuery.isLoading && !workspacesQuery.isError && Boolean(workspaces?.length)

  let workspaceHint: string | undefined
  if (workspacesQuery.isLoading) {
    workspaceHint = t('admin.libraries.create.workspacesLoading')
  } else if (workspacesQuery.isSuccess && workspaces?.length === 0) {
    workspaceHint = t('admin.libraries.create.noWorkspaces')
  }

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (pending || !workspacesReady) return
    const trimmedName = name.trim()
    setNameError(trimmedName ? null : t('admin.libraries.create.nameRequired'))
    setWorkspaceError(workspaceAvailable ? null : t('admin.libraries.create.workspaceRequired'))
    if (!trimmedName || !workspaceAvailable) return reportErrors()
    setPending(true)
    setSubmitError(null)
    try {
      await onCreate({ workspaceId, name: trimmedName })
      onOpenChange(false)
    } catch (error: unknown) {
      // The workspace write gate answers 401 (and some boundaries 403) for a
      // caller who may not author libraries there. That is a permission answer,
      // not an unclear result, and it is never replayed.
      const denied = error instanceof ApiError && (error.status === 401 || error.status === 403)
      setSubmitError(
        denied ? t('admin.libraries.create.forbidden') : t('admin.libraries.create.failed'),
      )
    } finally {
      setPending(false)
    }
  }

  return (
    <Modal
      open={open}
      onOpenChange={onOpenChange}
      dismissible={!pending}
      title={t('admin.libraries.create.action')}
      footer={
        <>
          <Button disabled={pending} onClick={() => onOpenChange(false)}>
            {t('common.cancel')}
          </Button>
          <Button
            type="submit"
            form={formId}
            variant="default"
            disabled={pending || !workspacesReady}
          >
            {pending ? t('admin.libraries.create.submitting') : t('admin.libraries.create.action')}
          </Button>
        </>
      }
    >
      <form ref={form} id={formId} className="grid gap-3" noValidate onSubmit={submit}>
        {workspacesQuery.isError && (
          <ErrorState
            title={t('admin.libraries.create.workspacesFailed')}
            onRetry={() => void workspacesQuery.refetch()}
            retrying={workspacesQuery.isFetching}
          />
        )}
        <Field
          id={`${formId}-workspace`}
          label={t('admin.libraries.create.workspaceLabel')}
          required
          description={workspaceHint}
          error={workspaceError ?? undefined}
        >
          {(control) => (
            <Select
              {...control}
              value={workspaceAvailable ? workspaceId : ''}
              placeholder={t('admin.libraries.create.workspacePlaceholder')}
              options={(workspaces ?? []).map(({ id, displayName }) => ({
                value: id,
                label: displayName,
              }))}
              disabled={pending || !workspacesReady}
              onValueChange={(value) => {
                setSelectedWorkspaceId(value)
                setWorkspaceError(null)
              }}
            />
          )}
        </Field>
        <Field
          id={`${formId}-name`}
          label={t('admin.libraries.create.nameLabel')}
          required
          error={nameError ?? undefined}
        >
          {(control) => (
            <Input
              {...control}
              value={name}
              autoComplete="off"
              disabled={pending}
              onChange={(event) => {
                setName(event.target.value)
                setNameError(null)
              }}
            />
          )}
        </Field>
        {submitError && (
          <p className="field-error" role="alert">
            {submitError}
          </p>
        )}
      </form>
    </Modal>
  )
}
