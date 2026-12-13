import {
  ActionGroup,
  Button as SharedButton,
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  ErrorState as MedeoErrorState,
  Popover,
  PopoverContent,
  PopoverTrigger,
  Tabs as SharedTabs,
  TabsContent,
  TabsList,
  TabsTrigger,
  Textarea,
} from '@/components/ui'
import { AlertTriangle, ChevronRight, Copy, Inbox, LoaderCircle, X } from 'lucide-react'
import {
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ComponentProps,
  type ReactElement,
  type ReactNode,
  type RefObject,
} from 'react'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import type { DemoScenario } from '@/shared/types'
import { Tooltip } from './Tooltip'

export { ActionGroup }

let dialogGeneration = 0

export function DetailPopover({
  hint,
  trigger,
  ...content
}: Omit<ComponentProps<typeof PopoverContent>, 'onCloseAutoFocus'> & {
  hint: string
  trigger: ReactElement
}) {
  const restoring = useRef(false)
  return (
    <Popover>
      <Tooltip content={hint}>
        <PopoverTrigger
          asChild
          onFocus={(event) => {
            if (restoring.current) event.preventDefault()
          }}
        >
          {trigger}
        </PopoverTrigger>
      </Tooltip>
      <PopoverContent
        {...content}
        onCloseAutoFocus={() => {
          // Radix restores focus synchronously. Escape must not reopen the hint.
          restoring.current = true
          queueMicrotask(() => {
            restoring.current = false
          })
        }}
      />
    </Popover>
  )
}

type ButtonProps = ComponentProps<typeof SharedButton>

export function Button({ variant = 'outline', ...props }: ButtonProps) {
  return <SharedButton {...props} variant={variant} />
}

export function IconButton({
  label,
  title,
  hint = true,
  children,
  ...props
}: ButtonProps & { label: string; children: ReactNode; hint?: boolean }) {
  const button = (
    <Button size="icon" variant="ghost" aria-label={label} {...props}>
      {children}
    </Button>
  )
  // A tooltip is its own dismissable layer. Close controls and controls that
  // receive focus inside a dialog keep Escape for the dialog itself, so they
  // render the same button without a hint.
  if (!hint) return button
  return <Tooltip content={title ?? label}>{button}</Tooltip>
}

export function Badge({
  children,
  tone = 'neutral',
}: Readonly<{
  children: ReactNode
  tone?: string | undefined
}>) {
  return (
    <span data-slot="badge" className={`badge badge--${tone}`}>
      <span className="badge__label">{children}</span>
    </span>
  )
}

export function Panel({
  children,
  className = '',
}: Readonly<{ children: ReactNode; className?: string }>) {
  return (
    <section data-slot="card" className={`panel ${className}`}>
      {children}
    </section>
  )
}

export function SettingsList({
  label,
  children,
}: Readonly<{ label: string; children: ReactNode }>) {
  return (
    <ul className="settings-list" data-slot="settings-list" aria-label={label}>
      {children}
    </ul>
  )
}

export function SettingsListItem({
  title,
  description,
  summary,
  actions,
  children,
}: Readonly<{
  title: string
  description?: ReactNode
  summary?: ReactNode
  actions?: ReactNode
  children: ReactNode
}>) {
  const [expanded, setExpanded] = useState(false)
  const detailsId = useId()
  return (
    <li className="settings-row" data-slot="settings-row" aria-label={title}>
      <div className="settings-row__identity">
        <button
          className="settings-row__toggle"
          type="button"
          aria-expanded={expanded}
          aria-controls={detailsId}
          onClick={() => setExpanded((current) => !current)}
        >
          <ChevronRight size={14} aria-hidden="true" />
          <span>{title}</span>
        </button>
        {description && <div className="settings-row__description">{description}</div>}
      </div>
      {summary != null && <div className="settings-row__summary">{summary}</div>}
      {actions && <div className="settings-row__actions">{actions}</div>}
      <div id={detailsId} className="settings-row__details" hidden={!expanded}>
        {children}
      </div>
    </li>
  )
}

export function PageHeader({
  eyebrow,
  title,
  description,
  actions,
}: Readonly<{
  eyebrow?: string | undefined
  title: string
  description?: string | undefined
  actions?: ReactNode
}>) {
  return (
    <header data-slot="page-header" className="page-header">
      <div>
        {eyebrow && <div className="eyebrow">{eyebrow}</div>}
        <h1>{title}</h1>
        {description && <p>{description}</p>}
      </div>
      {actions && <ActionGroup className="page-header__actions">{actions}</ActionGroup>}
    </header>
  )
}

type FocusFallback = () => HTMLElement | null

function useDialogFocus(
  open: boolean,
  initialFocus?: RefObject<HTMLElement | null>,
  fallbackFocus?: FocusFallback,
) {
  const opener = useRef<HTMLElement | null>(null)
  const closedAt = useRef<number | null>(null)
  // Radix can deliver the first close after a second dialog has opened and closed.
  useLayoutEffect(() => {
    if (!open) return
    dialogGeneration++
    closedAt.current = null
    return () => {
      closedAt.current = dialogGeneration
    }
  }, [open])

  // Remember the last control focused while the dialog is closed. Radix moves
  // focus into the layer before an open handler can read it, so the opener
  // cannot be captured reliably from onOpenAutoFocus.
  useEffect(() => {
    if (open) return
    const remember = () => {
      const active = document.activeElement
      if (active instanceof HTMLElement) opener.current = active
    }
    document.addEventListener('focusin', remember)
    document.addEventListener('pointerdown', remember, true)
    document.addEventListener('keydown', remember, true)
    return () => {
      document.removeEventListener('focusin', remember)
      document.removeEventListener('pointerdown', remember, true)
      document.removeEventListener('keydown', remember, true)
    }
  }, [open])
  return {
    onOpenAutoFocus(event: Event) {
      if (!opener.current || !opener.current.isConnected) {
        const active = document.activeElement
        if (active instanceof HTMLElement && active !== document.body) {
          opener.current = active
        }
      }
      if (initialFocus?.current) {
        event.preventDefault()
        initialFocus.current.focus()
      }
    },
    onCloseAutoFocus(event: Event) {
      if (closedAt.current !== dialogGeneration) {
        event.preventDefault()
        return
      }
      const focused = document.activeElement
      // FocusScope closes asynchronously. Preserve focus already moved outside it.
      if (
        focused instanceof HTMLElement &&
        focused !== document.body &&
        focused !== document.documentElement &&
        event.currentTarget instanceof Node &&
        !event.currentTarget.contains(focused)
      ) {
        event.preventDefault()
        return
      }
      const target = opener.current
      if (target?.isConnected && !target.matches(':disabled')) {
        event.preventDefault()
        target.focus()
        return
      }
      const next = fallbackFocus?.()
      if (next) {
        event.preventDefault()
        next.focus()
        return
      }
      const label = target?.getAttribute('aria-label')
      if (label) {
        event.preventDefault()
        document.querySelector<HTMLElement>(`[aria-label="${CSS.escape(label)}"]`)?.focus()
      }
    },
  }
}

function revealDialogControl(body: HTMLElement, target: Element) {
  if (body.contains(target) && target.getBoundingClientRect().height <= body.clientHeight - 16) {
    target.scrollIntoView?.({ block: 'nearest', inline: 'nearest' })
  }
}

// If the heading and actions leave less than a field and its label, scroll the whole dialog.
function fitDialog(dialog: HTMLDivElement | null) {
  if (!dialog || typeof ResizeObserver === 'undefined') return
  const observer = new ResizeObserver(() => {
    const header = dialog.firstElementChild?.clientHeight ?? 0
    const footer = dialog.querySelector(':scope > .dialog-footer')?.clientHeight ?? 0
    const available = dialog.clientHeight - header - footer
    const scrollAll = available < 6 * parseFloat(getComputedStyle(dialog).fontSize)
    dialog.toggleAttribute('data-scroll-all', scrollAll)
    // Text zoom can move the focused field after the keyboard event has finished.
    const active = document.activeElement
    if (active && (scrollAll || active.matches(':focus-visible')) && !dialog.matches(':active')) {
      revealDialogControl(dialog, active)
    }
  })
  observer.observe(dialog)
  for (const child of dialog.children) observer.observe(child)
  return () => observer.disconnect()
}

export function Modal({
  open,
  onOpenChange,
  title,
  description,
  children,
  footer,
  wide = false,
  initialFocus,
  fallbackFocus,
  dismissible = true,
}: Readonly<{
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description?: string | undefined
  children?: ReactNode
  footer?: ReactNode
  wide?: boolean
  initialFocus?: RefObject<HTMLElement | null>
  fallbackFocus?: FocusFallback | undefined
  dismissible?: boolean
}>) {
  const { t } = useTranslation()
  const focus = useDialogFocus(open, initialFocus, fallbackFocus)
  // Scrolling during pointer focus can move the target before pointerup.
  const pointerDown = useRef(false)
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (next || dismissible) onOpenChange(next)
      }}
    >
      <DialogContent
        ref={fitDialog}
        className={`dialog-content ${wide ? 'dialog-content--wide' : ''}`}
        {...focus}
        {...(!description && { 'aria-describedby': undefined })}
      >
        <DialogHeader className="modal-heading">
          <DialogTitle>{title}</DialogTitle>
          <DialogClose asChild>
            <IconButton label={t('common.close')} hint={false} disabled={!dismissible}>
              <X size={18} />
            </IconButton>
          </DialogClose>
          {description && <DialogDescription>{description}</DialogDescription>}
        </DialogHeader>
        {children != null && (
          <div
            className="dialog-body"
            onPointerDownCapture={() => {
              pointerDown.current = true
            }}
            onPointerUpCapture={() => {
              pointerDown.current = false
            }}
            onPointerCancelCapture={() => {
              pointerDown.current = false
            }}
            onKeyDownCapture={() => {
              pointerDown.current = false
            }}
            onFocus={(event) => {
              if (!pointerDown.current) revealDialogControl(event.currentTarget, event.target)
            }}
          >
            {children}
          </div>
        )}
        {footer && <DialogFooter>{footer}</DialogFooter>}
      </DialogContent>
    </Dialog>
  )
}

type Confirmation = Readonly<{
  action: string
  label?: string
  description: string
  disabled?: boolean | undefined
  onConfirm: () => void
}>

export function ConfirmDialog({
  action,
  label = action,
  description,
  disabled,
  pending,
  error,
  onConfirm,
  onClose,
  fallbackFocus,
}: Confirmation & {
  onClose: () => void
  fallbackFocus?: FocusFallback
  pending?: boolean
  error?: string | undefined
}) {
  const { t } = useTranslation()
  const cancel = useRef<HTMLButtonElement>(null)
  return (
    <Modal
      open
      onOpenChange={onClose}
      initialFocus={cancel}
      fallbackFocus={fallbackFocus}
      dismissible={!pending}
      title={label}
      description={description}
      footer={
        <>
          {error && !pending && (
            <span className="pui-field__error basis-full" role="alert">
              {error}
            </span>
          )}
          <Button ref={cancel} disabled={pending} onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button
            variant="destructive"
            disabled={disabled}
            aria-disabled={pending}
            aria-busy={pending}
            onClick={() => {
              if (!pending) onConfirm()
            }}
          >
            {pending && <LoaderCircle className="spin" size={14} aria-hidden="true" />}
            {action}
          </Button>
        </>
      }
    />
  )
}

export function ConfirmAction(props: Confirmation) {
  const [open, setOpen] = useState(false)
  return (
    <>
      <Button
        size="sm"
        aria-label={props.label}
        disabled={props.disabled}
        onClick={() => setOpen(true)}
      >
        {props.action}
      </Button>
      {open && (
        <ConfirmDialog
          {...props}
          onClose={() => setOpen(false)}
          onConfirm={() => {
            setOpen(false)
            props.onConfirm()
          }}
        />
      )}
    </>
  )
}

export function Drawer({
  open,
  onOpenChange,
  title,
  description,
  children,
  footer,
  onEscapeKeyDown,
  fallbackFocus,
}: Readonly<{
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description?: ReactNode
  children: ReactNode
  footer?: ReactNode
  onEscapeKeyDown?: (event: KeyboardEvent) => void
  fallbackFocus?: FocusFallback
}>) {
  const { t } = useTranslation()
  const focus = useDialogFocus(open, undefined, fallbackFocus)
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        ref={fitDialog}
        className="drawer-content"
        {...(description == null && { 'aria-describedby': undefined })}
        onEscapeKeyDown={onEscapeKeyDown}
        {...focus}
      >
        <DialogHeader className="modal-heading drawer-heading">
          <DialogTitle>{title}</DialogTitle>
          <DialogClose asChild>
            <IconButton label={t('common.close')} hint={false}>
              <X size={18} />
            </IconButton>
          </DialogClose>
          {description != null && <DialogDescription>{description}</DialogDescription>}
        </DialogHeader>
        <div className="drawer-body">{children}</div>
        {footer && <DialogFooter className="drawer-footer">{footer}</DialogFooter>}
      </DialogContent>
    </Dialog>
  )
}

export function CopyButton({
  value,
  label,
  className,
  iconOnly,
}: Readonly<{
  value: string
  label?: string | undefined
  className?: string | undefined
  /** Renders the icon alone, with `label` carried as the accessible name. */
  iconOnly?: boolean | undefined
}>) {
  const { t } = useTranslation()
  const text = label ?? t('common.copy')
  const [manualValue, setManualValue] = useState<string | null>(null)
  const inputRef = useRef<HTMLTextAreaElement>(null)
  if (manualValue !== null && manualValue !== value) setManualValue(null)

  const copy = async () => {
    try {
      const clipboard = navigator.clipboard
      if (typeof clipboard?.writeText === 'function') {
        await clipboard.writeText(value)
        toast.success(t('common.copied'))
        return
      }
    } catch {
      // Respect denied clipboard access. Let the reader copy from the selection.
    }
    setManualValue(value)
  }

  const button = (
    <Button
      size="sm"
      variant="ghost"
      className={className ?? ''}
      {...(iconOnly ? { 'aria-label': text } : {})}
      onClick={() => {
        void copy()
      }}
    >
      <Copy size={14} />
      {iconOnly ? null : text}
    </Button>
  )

  return (
    <>
      {iconOnly ? <Tooltip content={text}>{button}</Tooltip> : button}
      {manualValue === value && (
        <Modal
          open
          title={t('common.copyManually')}
          description={t('common.copyManualHelp')}
          initialFocus={inputRef}
          onOpenChange={(open) => {
            if (!open) setManualValue(null)
          }}
        >
          <Textarea
            ref={inputRef}
            aria-label={t('common.copyText')}
            value={manualValue}
            readOnly
            rows={5}
            onFocus={(event) => event.currentTarget.select()}
          />
        </Modal>
      )}
    </>
  )
}

export function NoticeState({
  title,
  description,
  icon,
  action,
}: Readonly<{
  title: string
  description?: string | undefined
  icon: ReactNode
  action?: ReactNode
}>) {
  return (
    <div className="state-card state-card--stacked">
      {icon}
      <div>
        <strong>{title}</strong>
        {description && <p>{description}</p>}
        {action}
      </div>
    </div>
  )
}

export function ScreenState({
  scenario,
  emptyText,
  emptyHint,
  action,
  errorText,
  onRetry,
  children,
}: Readonly<{
  scenario: DemoScenario
  emptyText?: string
  // What the operator can do next — an empty screen must never be a dead end.
  emptyHint?: string | undefined
  action?: ReactNode
  errorText?: string
  onRetry?: () => void
  children: ReactNode
}>) {
  const { t } = useTranslation()
  if (scenario === 'loading')
    return (
      <LoadingState>
        <span className="skeleton-line" />
        <span className="skeleton-line short" />
      </LoadingState>
    )
  if (scenario === 'error')
    return (
      <ErrorState
        title={t('common.error')}
        description={errorText ?? t('common.errorHint')}
        onRetry={onRetry}
      />
    )
  if (scenario === 'empty')
    return (
      <NoticeState
        title={emptyText ?? t('common.empty')}
        description={emptyHint}
        icon={<Inbox size={26} aria-hidden="true" />}
        action={action}
      />
    )
  return <>{children}</>
}

export function Segmented<Value extends string>({
  value,
  onChange,
  items,
  label,
}: Readonly<{
  value: Value
  onChange: (value: Value) => void
  items: ReadonlyArray<{ value: Value; label: string }>
  label: string
}>) {
  return (
    <div className="segmented" role="group" aria-label={label}>
      {items.map((item) => (
        <Button
          variant="ghost"
          size="sm"
          key={item.value}
          aria-pressed={value === item.value}
          onClick={() => onChange(item.value)}
        >
          {item.label}
        </Button>
      ))}
    </div>
  )
}

export function Tabs<Value extends string>({
  id,
  label,
  value,
  onChange,
  items,
  children,
}: Readonly<{
  id: string
  label: string
  value: Value
  onChange: (value: Value) => void
  items: ReadonlyArray<{ value: Value; label: string; suffix?: ReactNode }>
  children: ReactNode
}>) {
  return (
    <SharedTabs
      id={id}
      className="page-tabs"
      value={value}
      onValueChange={(next) => {
        const selected = items.find((item) => item.value === next)
        if (selected) onChange(selected.value)
      }}
    >
      <TabsList aria-label={label}>
        {items.map((item) => (
          <TabsTrigger key={item.value} value={item.value}>
            {item.label}
            {item.suffix && (
              <span className="tabs-count" aria-hidden="true">
                {item.suffix}
              </span>
            )}
          </TabsTrigger>
        ))}
      </TabsList>
      {items.map((item) => (
        <TabsContent key={item.value} value={item.value} tabIndex={-1}>
          {value === item.value ? children : null}
        </TabsContent>
      ))}
    </SharedTabs>
  )
}

export function Progress({
  value,
  label,
  tone = 'accent',
}: Readonly<{
  value: number
  label: string
  tone?: 'accent' | 'ready' | 'processing' | 'sparse'
}>) {
  const boundedValue = Math.max(0, Math.min(100, value))
  return (
    <progress
      className={`progress progress--${tone}`}
      data-slot="progress"
      aria-label={label}
      aria-valuenow={boundedValue}
      value={boundedValue}
      max={100}
    />
  )
}

export function LoadingState({
  label,
  className = '',
  children,
}: Readonly<{ label?: string; className?: string; children?: ReactNode }>) {
  const { t } = useTranslation()
  return (
    <output className={`state-card ${className}`}>
      <LoaderCircle className="spin" size={22} aria-hidden="true" />
      <span>
        <strong>{label ?? t('common.loading')}</strong>
        {children}
      </span>
    </output>
  )
}

export function ErrorState({
  title,
  description,
  onRetry,
  retryLabel,
  retrying = false,
  className = '',
}: Readonly<{
  title: string
  description?: string | undefined
  onRetry?: (() => void) | undefined
  retryLabel?: ReactNode
  retrying?: boolean
  className?: string
}>) {
  const { t } = useTranslation()
  return (
    <MedeoErrorState
      title={title}
      message={description}
      icon={<AlertTriangle size={22} />}
      className={className}
      actions={
        onRetry && (
          <Button size="sm" onClick={onRetry} disabled={retrying} aria-busy={retrying}>
            {retryLabel ?? t('common.tryAgain')}
          </Button>
        )
      }
    />
  )
}
