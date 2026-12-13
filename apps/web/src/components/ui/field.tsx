import {
  forwardRef,
  useId,
  useImperativeHandle,
  useRef,
  useState,
  type AriaAttributes,
  type ComponentProps,
  type ComponentPropsWithoutRef,
  type ReactNode,
} from 'react'
import { Search } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { classes } from './classes'
import { Checkbox } from './checkbox'
import { Input } from './input'

export type InputProps = ComponentPropsWithoutRef<'input'>

export function SearchBox({
  value,
  onChange,
  placeholder,
  ...inputProps
}: Readonly<
  Omit<ComponentProps<'input'>, 'className' | 'defaultValue' | 'onChange' | 'type' | 'value'> & {
    value: string
    placeholder: string
    onChange: (value: string) => void
  }
>) {
  return (
    <div className="search-box">
      <Search size={16} aria-hidden="true" />
      <Input
        type="search"
        placeholder={placeholder}
        aria-label={placeholder}
        {...inputProps}
        value={value}
        onChange={(event) => onChange(event.target.value)}
      />
    </div>
  )
}

const NumberInput = forwardRef<HTMLInputElement, InputProps & { label: string }>(
  function NumberInput({ label, disabled, readOnly, ...props }, ref) {
    const { t } = useTranslation()
    const input = useRef<HTMLInputElement>(null)
    useImperativeHandle(ref, () => input.current!, [])

    function changeStep(direction: -1 | 1) {
      const control = input.current
      if (!control || control.disabled || control.readOnly) return
      const before = control.value
      if (direction === -1) control.stepDown()
      else control.stepUp()
      if (control.value !== before) {
        control.dispatchEvent(new Event('input', { bubbles: true }))
      }
    }

    const control = (
      <Input {...props} type="number" disabled={disabled} readOnly={readOnly} ref={input} />
    )
    if (String(props.step).toLowerCase() === 'any') return control
    const value = props.value === '' ? NaN : Number(props.value)
    const atMin = value <= Number(props.min)
    const atMax = value >= Number(props.max)

    return (
      <span className="pui-number-input">
        {control}
        <span className="pui-number-input__actions">
          <button
            type="button"
            className="pui-number-input__step"
            aria-label={t('common.decreaseNumber', { label })}
            disabled={disabled || readOnly}
            aria-disabled={atMin || undefined}
            onClick={() => !atMin && changeStep(-1)}
          >
            <span aria-hidden="true">−</span>
          </button>
          <button
            type="button"
            className="pui-number-input__step"
            aria-label={t('common.increaseNumber', { label })}
            disabled={disabled || readOnly}
            aria-disabled={atMax || undefined}
            onClick={() => !atMax && changeStep(1)}
          >
            <span aria-hidden="true">+</span>
          </button>
        </span>
      </span>
    )
  },
)

export interface FieldControlProps extends Pick<
  AriaAttributes,
  'aria-describedby' | 'aria-invalid'
> {
  id: string
  required?: boolean | undefined
}

export interface FieldProps extends Pick<AriaAttributes, 'aria-describedby' | 'aria-invalid'> {
  id?: string | undefined
  label: ReactNode
  description?: ReactNode
  error?: ReactNode
  required?: boolean | undefined
  className?: string | undefined
  children: (control: FieldControlProps) => ReactNode
}

export function Field({
  id,
  label,
  description,
  error,
  required,
  className,
  children,
  'aria-describedby': existingDescription,
  'aria-invalid': invalid,
}: FieldProps) {
  const generatedId = useId()
  const controlId = id ?? generatedId
  const { t } = useTranslation()
  const [missingSelection, setMissingSelection] = useState(false)
  const message = error ?? (missingSelection ? t('common.requiredField') : undefined)
  const hasDescription = Boolean(description) || description === 0
  const hasError = Boolean(message) || message === 0
  const descriptionId = hasDescription ? `${controlId}-description` : undefined
  const errorId = hasError ? `${controlId}-error` : undefined
  const describedBy = classes(existingDescription, descriptionId, errorId) || undefined

  return (
    <div
      className={classes('pui-field', className)}
      onFocus={({ target }) => {
        // Native validation focuses Radix's hidden select, not its visible trigger.
        if (
          target instanceof HTMLSelectElement &&
          target.ariaHidden === 'true' &&
          !target.validity.valid
        ) {
          setMissingSelection(true)
          document.getElementById(controlId)?.focus()
        }
      }}
      onChange={missingSelection ? () => setMissingSelection(false) : undefined}
    >
      <label className="pui-field__label" htmlFor={controlId}>
        {label}
        {required && (
          <span aria-hidden="true" className="pui-field__required">
            {'\u00a0*'}
          </span>
        )}
      </label>
      {hasDescription && (
        <div className="pui-field__description" id={descriptionId}>
          {description}
        </div>
      )}
      {children({
        id: controlId,
        required,
        'aria-describedby': describedBy,
        'aria-invalid': hasError || invalid,
      })}
      {hasError && (
        <div className="pui-field__error" id={errorId}>
          {message}
        </div>
      )}
    </div>
  )
}

export function CheckboxField({
  checked,
  label,
  description,
  onChange,
}: Readonly<{
  checked: boolean
  label: string
  description: string
  onChange: (checked: boolean) => void
}>) {
  const descriptionId = useId()
  return (
    <label className="settings-checkbox">
      <Checkbox
        aria-label={label}
        aria-describedby={descriptionId}
        checked={checked}
        onCheckedChange={(value) => onChange(value === true)}
      />
      <span>
        <strong>{label}</strong>
        <small id={descriptionId}>{description}</small>
      </span>
    </label>
  )
}

export function CheckboxGroup<T extends string>({
  label,
  options,
  value,
  onValueChange,
  onBlur,
  error,
  description,
  required,
  searchPlaceholder,
  className,
}: Readonly<{
  label: string
  options: readonly { value: T; label: string }[]
  value: readonly T[]
  onValueChange: (value: T[]) => void
  onBlur?: () => void
  error?: ReactNode
  description?: ReactNode
  required?: boolean
  searchPlaceholder?: string | undefined
  className?: string
}>) {
  const { t } = useTranslation()
  const id = useId()
  const [search, setSearch] = useState('')
  const needle = searchPlaceholder && search.trim().toLocaleLowerCase()
  const visible = needle
    ? options.filter((item) => item.label.toLocaleLowerCase().includes(needle))
    : options
  return (
    <fieldset
      className={classes('field-group', className)}
      aria-describedby={
        classes(Boolean(description) && `${id}-hint`, Boolean(error) && `${id}-error`) || undefined
      }
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) onBlur?.()
      }}
    >
      <legend>
        {label}
        {required && (
          <span aria-hidden="true" className="pui-field__required">
            {'\u00a0*'}
          </span>
        )}
      </legend>
      {description && (
        <div id={`${id}-hint`} className="pui-field__description">
          {description}
        </div>
      )}
      {searchPlaceholder && (
        <div className="toolbar">
          <SearchBox placeholder={searchPlaceholder} value={search} onChange={setSearch} />
          <output>{t('common.selectedCount', { count: value.length })}</output>
        </div>
      )}
      {visible.length === 0 ? (
        <output>{t('common.noMatches')}</output>
      ) : (
        <div className="choice-grid">
          {visible.map((item) => (
            <label key={item.value}>
              <Checkbox
                checked={value.includes(item.value)}
                onCheckedChange={(checked) =>
                  onValueChange(
                    checked === true
                      ? [...value, item.value]
                      : value.filter((entry) => entry !== item.value),
                  )
                }
              />
              {item.label}
            </label>
          ))}
        </div>
      )}
      {error && (
        <div id={`${id}-error`} className="pui-field__error" role="alert">
          {error}
        </div>
      )}
    </fieldset>
  )
}

export interface TextFieldProps extends InputProps {
  label: string
  description?: ReactNode
  error?: ReactNode
  fieldClassName?: string
}

export const TextField = forwardRef<HTMLInputElement, TextFieldProps>(function TextField(
  {
    id,
    label,
    description,
    error,
    fieldClassName,
    required,
    'aria-describedby': describedBy,
    'aria-invalid': invalid,
    ...props
  },
  ref,
) {
  return (
    <Field
      id={id}
      label={label}
      description={description}
      error={error}
      className={fieldClassName}
      required={required}
      aria-describedby={describedBy}
      aria-invalid={invalid}
    >
      {(control) =>
        props.type === 'number' ? (
          <NumberInput {...props} {...control} label={label} ref={ref} />
        ) : (
          <Input {...props} {...control} ref={ref} />
        )
      }
    </Field>
  )
})
