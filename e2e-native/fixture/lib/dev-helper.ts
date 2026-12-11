// A module that is no component: the dev lab shows its value, and the runner changes the text of it (the flow reload).
export const helperValue = 'HELPER_A'

// The dev lab catches this error and asks the dev server to symbolicate its stack (the flow helper): the first frame has
// to name the line of the `throw` below. The runner reads that line from this file, so the line may move.
export function throwDeviceError(): never {
    throw new Error('N6_DEVICE')
}
