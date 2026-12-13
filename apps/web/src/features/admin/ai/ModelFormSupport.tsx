import { TextField } from '@/components/ui'

export function PriceField({
  label,
  value,
  onChange,
  required = true,
}: Readonly<{
  label: string
  value: string
  onChange: (value: string) => void
  required?: boolean
}>) {
  return (
    <TextField
      label={label}
      required={required}
      inputMode="decimal"
      pattern="0*\d{1,10}(\.\d{1,8}0*)?"
      value={value}
      onChange={(event) => onChange(event.target.value)}
    />
  )
}
