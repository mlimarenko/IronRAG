import type * as React from 'react'
import { cva, type VariantProps } from 'class-variance-authority'
import { cn } from 'cn'
import { Slot } from 'radix-ui'

const buttonVariants = cva(
  "pui-button group/button bg-clip-padding text-sm font-medium whitespace-normal select-none focus-visible:border-ring aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 [&_svg]:pointer-events-none [&_svg:not([class*='size-'])]:size-4",
  {
    variants: {
      variant: {
        default: 'pui-button--default',
        outline: 'pui-button--outline',
        secondary: 'pui-button--secondary',
        ghost: 'pui-button--ghost',
        destructive: 'pui-button--destructive',
        link: 'pui-button--link',
      },
      size: {
        default: 'pui-button--size-default',
        xs: 'pui-button--size-xs',
        sm: 'pui-button--size-sm',
        lg: 'pui-button--size-lg',
        icon: 'pui-button--size-icon',
        'icon-xs': 'pui-button--size-icon-xs',
        'icon-sm': 'pui-button--size-icon-sm',
        'icon-lg': 'pui-button--size-icon-lg',
      },
    },
  },
)

export type ButtonProps = React.ComponentProps<'button'> &
  VariantProps<typeof buttonVariants> & {
    asChild?: boolean
  }

function Button({
  className,
  variant = 'default',
  size = 'default',
  asChild = false,
  type,
  ...props
}: ButtonProps) {
  const Comp = asChild ? Slot.Root : 'button'

  return (
    <Comp
      data-slot="button"
      data-variant={variant}
      data-size={size}
      type={asChild ? type : (type ?? 'button')}
      className={cn(buttonVariants({ variant, size }), className)}
      {...props}
    />
  )
}

export { Button }
