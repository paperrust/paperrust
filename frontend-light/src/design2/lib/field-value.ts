// Value of a custom field as short text for the table. Pure functions.
import type { CustomField } from '../../api/v1'

export function fieldText(def: Pick<CustomField, 'data_type' | 'extra_data'> | undefined, value: unknown, o: { locale?: string; yes: string; no: string; title: (id: number) => string }): string {
  if (value === null || value === undefined || value === '') return ''
  switch (def?.data_type) {
    case 'boolean':
      return value ? o.yes : o.no
    case 'date': {
      const d = new Date(`${String(value).slice(0, 10)}T00:00:00`)
      return Number.isNaN(+d) ? String(value) : new Intl.DateTimeFormat(o.locale, { year: 'numeric', month: 'short', day: 'numeric' }).format(d)
    }
    case 'monetary': {
      const m = /^([A-Z]{3})?(-?[\d.]+)$/.exec(String(value))
      const cur = m?.[1] ?? def.extra_data?.default_currency
      if (!m) return String(value)
      return cur ? new Intl.NumberFormat(o.locale, { style: 'currency', currency: cur }).format(+m[2]) : m[2]
    }
    case 'select':
      return def.extra_data?.select_options?.find((x) => x.id === value)?.label ?? ''
    case 'documentlink':
      return Array.isArray(value) ? value.map((x) => o.title(+x)).join(', ') : ''
    case 'integer':
    case 'float':
      return new Intl.NumberFormat(o.locale, { maximumFractionDigits: 10 }).format(Number(value))
  }
  return String(value)
}
