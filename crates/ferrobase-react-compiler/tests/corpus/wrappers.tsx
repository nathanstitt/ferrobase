import { forwardRef, memo } from 'react'
export const Field = forwardRef<HTMLInputElement, { label: string }>(function Field({ label }, ref) {
    return <label>{label}<input ref={ref} /></label>
})
export const Badge = memo(({ count }: { count: number }) => {
    return <span>{count > 99 ? '99+' : count}</span>
})
