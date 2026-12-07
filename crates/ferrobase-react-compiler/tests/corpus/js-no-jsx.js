// A `.js` file with no JSX and no component or hook: both compilers leave it as it is.
export function clamp(value, low, high) {
    return value < low ? low : value > high ? high : value
}
