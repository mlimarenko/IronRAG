import {
  ActionGroup,
  Dialog as MedeoDialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogOverlay,
  DialogTitle,
  ErrorState as MedeoErrorState,
} from '@piping-space/ui'
import * as Dialog from '@radix-ui/react-dialog'
import { AlertTriangle, ChevronRight, Copy, Inbox, LoaderCircle, Search, X } from 'lucide-react'
import {
  useId,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type ComponentProps,
  type ReactNode,
  type RefObject,
} from 'react'
import { toast } from 'sonner'
import { useTranslation } from 'react-i18next'
import type { DemoScenario } from '@/shared/types'

export { ActionGroup }

type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: 'primary' | 'secondary' | 'ghost' | 'danger'
  size?: 'sm' | 'md' | 'icon'
}

export function Button({
  variant = 'secondary',
  size = 'md',
  className = '',
  ...props
}: ButtonProps) {
  // `type` defaults to "submit" inside a <form>; every caller that wants that
  // passes type="submit" explicitly, so "button" is the safe default here and
  // the spread still lets a caller override it.
  return (
    <button
      data-slot="button"
      type="button"
      className={`button button--${variant} button--${size} ${className}`}
      {...props}
    />
  )
}

export function IconButton({
  label,
  children,
  ...props
}: ButtonProps & { label: string; children: ReactNode }) {
  return (
    <Button size="icon" variant="ghost" aria-label={label} title={label} {...props}>
      {children}
    </Button>
  )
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
      <div className="settings-row__summary">{summary}</div>
      <div className="settings-row__actions">{actions}</div>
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

function useDialogFocus(initialFocus?: RefObject<HTMLElement | null>) {
  const opener = useRef<HTMLElement | null>(null)
  return {
    onOpenAutoFocus(event: Event) {
      opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null
      if (initialFocus?.current) {
        event.preventDefault()
        initialFocus.current.focus()
      }
    },
    onCloseAutoFocus(event: Event) {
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
      if (opener.current?.isConnected) {
        event.preventDefault()
        opener.current.focus()
      }
    },
  }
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
}: Readonly<{
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  description?: string | undefined
  children: ReactNode
  footer?: ReactNode
  wide?: boolean
  initialFocus?: RefObject<HTMLElement | null>
}>) {
  const { t } = useTranslation()
  const focus = useDialogFocus(initialFocus)
  return (
    <MedeoDialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className={`dialog-content ${wide ? 'dialog-content--wide' : ''}`}
        {...focus}
        {...(!description && { 'aria-describedby': undefined })}
      >
        <DialogHeader className="modal-heading">
          <DialogTitle>{title}</DialogTitle>
          <DialogClose asChild>
            <IconButton label={t('common.close')}>
              <X size={18} />
            </IconButton>
          </DialogClose>
          {description && <DialogDescription>{description}</DialogDescription>}
        </DialogHeader>
        <div className="dialog-body">{children}</div>
        {footer && <DialogFooter className="dialog-footer">{footer}</DialogFooter>}
      </DialogContent>
    </MedeoDialog>
  )
}

export function Drawer({
  open,
  onOpenChange,
  title,
  children,
  onEscapeKeyDown,
}: Readonly<{
  open: boolean
  onOpenChange: (open: boolean) => void
  title: string
  children: ReactNode
  onEscapeKeyDown?: (event: KeyboardEvent) => void
}>) {
  const { t } = useTranslation()
  const focus = useDialogFocus()
  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <DialogOverlay />
        <Dialog.Content
          className="drawer-content"
          aria-describedby={undefined}
          onEscapeKeyDown={onEscapeKeyDown}
          {...focus}
        >
          <div className="dialog-heading">
            <Dialog.Title>{title}</Dialog.Title>
            <Dialog.Close asChild>
              <IconButton label={t('common.close')}>
                <X size={18} />
              </IconButton>
            </Dialog.Close>
          </div>
          <div className="drawer-body">{children}</div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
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

  return (
    <>
      <Button
        size="sm"
        variant="ghost"
        className={className ?? ''}
        {...(iconOnly ? { title: text, 'aria-label': text } : {})}
        onClick={() => {
          void copy()
        }}
      >
        <Copy size={14} />
        {iconOnly ? null : text}
      </Button>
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
          <textarea
            ref={inputRef}
            className="input"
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
  emptyHint?: string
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
      // Not a checkmark: "nothing here yet" is not a success, and an icon
      // sitting beside the paragraph read as a stray glyph rather than part
      // of the state.
      <div className="state-card state-card--stacked">
        <Inbox size={26} />
        <div>
          <strong>{emptyText ?? t('common.empty')}</strong>
          {emptyHint && <p>{emptyHint}</p>}
          {action}
        </div>
      </div>
    )
  return <>{children}</>
}

export function Segmented({
  value,
  onChange,
  items,
  label,
}: Readonly<{
  value: string
  onChange: (value: string) => void
  items: Array<{ value: string; label: string }>
  label: string
}>) {
  return (
    <div className="segmented" role="group" aria-label={label}>
      {items.map((item) => (
        <button
          type="button"
          key={item.value}
          className={value === item.value ? 'is-active' : ''}
          onClick={() => onChange(item.value)}
        >
          {item.label}
        </button>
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
    <div className="tabs-layout" data-slot="tabs">
      <div className="tabs" data-slot="tabs-list" role="tablist" aria-label={label}>
        {items.map((item, index) => (
          <button
            key={item.value}
            type="button"
            data-slot="tabs-trigger"
            role="tab"
            id={`${id}-tab-${item.value}`}
            aria-controls={`${id}-panel-${item.value}`}
            aria-selected={value === item.value}
            tabIndex={value === item.value ? 0 : -1}
            onClick={() => onChange(item.value)}
            onKeyDown={(event) => {
              let nextIndex: number
              switch (event.key) {
                case 'ArrowRight':
                  nextIndex = (index + 1) % items.length
                  break
                case 'ArrowLeft':
                  nextIndex = (index + items.length - 1) % items.length
                  break
                case 'Home':
                  nextIndex = 0
                  break
                case 'End':
                  nextIndex = items.length - 1
                  break
                default:
                  return
              }
              event.preventDefault()
              const nextItem = items[nextIndex]
              if (!nextItem) return
              onChange(nextItem.value)
              const tabs =
                event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>(
                  '[role="tab"]',
                )
              tabs?.[nextIndex]?.focus()
            }}
          >
            {item.label}
            {item.suffix && <span aria-hidden="true">{item.suffix}</span>}
          </button>
        ))}
      </div>
      {items.map((item) => (
        <div
          key={item.value}
          className="tab-panel"
          data-slot="tabs-content"
          role="tabpanel"
          id={`${id}-panel-${item.value}`}
          aria-labelledby={`${id}-tab-${item.value}`}
          hidden={value !== item.value}
          tabIndex={0}
        >
          {value === item.value ? children : null}
        </div>
      ))}
    </div>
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
    <div className={`state-card ${className}`} role="status">
      <LoaderCircle className="spin" size={22} aria-hidden="true" />
      <div>
        <strong>{label ?? t('common.loading')}</strong>
        {children}
      </div>
    </div>
  )
}

export function ErrorState({
  title,
  description,
  onRetry,
  retrying = false,
  className = '',
}: Readonly<{
  title: string
  description?: string | undefined
  onRetry?: (() => void) | undefined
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
            {t('common.tryAgain')}
          </Button>
        )
      }
    />
  )
}

/** Single-line filter input used by every searchable list. */
export function SearchBox({
  value,
  onChange,
  placeholder,
  'aria-label': label,
  ...inputProps
}: Readonly<
  Omit<ComponentProps<'input'>, 'className' | 'defaultValue' | 'onChange' | 'value'> & {
    value: string
    onChange: (value: string) => void
  }
>) {
  const { t } = useTranslation()
  const hint = placeholder ?? t('common.search')
  return (
    <div className="search-box">
      <Search size={16} aria-hidden="true" />
      <input
        {...inputProps}
        className="input"
        value={value}
        onChange={(event) => onChange(event.target.value)}
        placeholder={hint}
        aria-label={label ?? hint}
      />
    </div>
  )
}
