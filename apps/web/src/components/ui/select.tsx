import { useState, type ComponentProps } from 'react'
import { cn } from 'cn'
import { Select as SelectPrimitive } from 'radix-ui'
import { CheckIcon, ChevronDownIcon, ChevronUpIcon } from 'lucide-react'

type SelectProps<T extends string> = Pick<
  ComponentProps<typeof SelectPrimitive.Trigger>,
  'id' | 'className' | 'aria-label' | 'aria-describedby' | 'aria-invalid' | 'disabled'
> & {
  required?: boolean | undefined
  pending?: boolean
  onBlur?: () => void
  placeholder?: string
  value: T | ''
  options: readonly { value: T; label: string; disabled?: boolean }[]
  onValueChange: (value: T) => void
}

export function Select<T extends string>({
  value,
  options,
  onValueChange,
  onBlur,
  placeholder,
  disabled,
  pending = false,
  required,
  className,
  ...trigger
}: SelectProps<T>) {
  const [open, setOpen] = useState(false)
  const blockActivation = pending
    ? (event: React.SyntheticEvent) => event.preventDefault()
    : undefined
  // Radix reserves "" for the placeholder. A reset choice is a real item.
  const hasReset = options.some((item) => item.value === '')
  const itemValue = (raw: string) => (hasReset ? `:${raw}` : raw)
  // Keep the trigger focused while a request is pending, but close its list.
  if (open && (pending || disabled)) setOpen(false)

  return (
    <SelectPrimitive.Root
      open={open}
      onOpenChange={setOpen}
      value={itemValue(value)}
      required={required}
      disabled={disabled}
      onValueChange={(next) => {
        const option = options.find((item) => itemValue(item.value) === next)
        if (option && !option.disabled && !disabled && !pending) onValueChange(option.value)
      }}
    >
      <SelectPrimitive.Trigger
        {...trigger}
        onBlur={() => {
          if (!open) onBlur?.()
        }}
        aria-disabled={pending || undefined}
        onPointerDown={blockActivation}
        onClick={blockActivation}
        onKeyDown={(event) => {
          if (!pending) return
          const typing = event.key.length === 1 && !event.ctrlKey && !event.altKey && !event.metaKey
          if (typing || ['Enter', 'ArrowUp', 'ArrowDown'].includes(event.key))
            event.preventDefault()
        }}
        data-slot="select-trigger"
        className={cn(
          'pui-input flex w-full max-w-full items-center justify-between gap-1.5 text-left text-sm aria-invalid:border-destructive data-placeholder:text-muted-foreground',
          !disabled && !pending && 'cursor-pointer hover:border-ring active:bg-muted',
          className,
        )}
      >
        <SelectPrimitive.Value data-slot="select-value" placeholder={placeholder} />
        <SelectPrimitive.Icon asChild>
          <ChevronDownIcon aria-hidden="true" className="size-4 shrink-0 text-muted-foreground" />
        </SelectPrimitive.Icon>
      </SelectPrimitive.Trigger>
      <SelectPrimitive.Portal>
        <SelectPrimitive.Content
          data-slot="select-content"
          position="item-aligned"
          className="z-[62] max-w-[calc(100vw-24px)] overflow-hidden rounded-lg border border-input bg-popover text-popover-foreground shadow-md"
        >
          <SelectPrimitive.ScrollUpButton className="flex justify-center py-1">
            <ChevronUpIcon className="size-4" aria-hidden="true" />
          </SelectPrimitive.ScrollUpButton>
          <SelectPrimitive.Viewport className="p-1">
            {options.map((option) => (
              <SelectPrimitive.Item
                key={option.value}
                value={itemValue(option.value)}
                disabled={option.disabled}
                data-slot="select-item"
                className="relative flex min-h-9 cursor-pointer items-center rounded-md py-1 pr-[32px] pl-[8px] text-sm outline-hidden select-none pointer-coarse:min-h-[44px] data-disabled:cursor-not-allowed data-disabled:text-muted-foreground data-highlighted:bg-primary data-highlighted:text-primary-foreground"
              >
                <SelectPrimitive.ItemText>{option.label}</SelectPrimitive.ItemText>
                <SelectPrimitive.ItemIndicator className="absolute right-[8px]">
                  <CheckIcon size={16} aria-hidden="true" />
                </SelectPrimitive.ItemIndicator>
              </SelectPrimitive.Item>
            ))}
          </SelectPrimitive.Viewport>
          <SelectPrimitive.ScrollDownButton className="flex justify-center py-1">
            <ChevronDownIcon className="size-4" aria-hidden="true" />
          </SelectPrimitive.ScrollDownButton>
        </SelectPrimitive.Content>
      </SelectPrimitive.Portal>
    </SelectPrimitive.Root>
  )
}
