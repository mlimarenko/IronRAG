export type ClassValue = string | number | false | null | undefined

/** Joins conditional class names for the product's local shadcn components. */
export function cn(...values: ClassValue[]): string {
  return values.filter(Boolean).join(' ')
}
