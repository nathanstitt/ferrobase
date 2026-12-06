// `lightningcss` for QuickJS. Rust parses the CSS with the Lightning CSS crate and gives the AST as JSON: for the
// web run the crate's own serde form, for a native run the form that uniwind's npm package gives its JS visitors
// (`CssAstForm` in uniwind.rs).

const ruleVisitor = (visitor, rule) =>
    typeof visitor.Rule === 'function' ? visitor.Rule : visitor.Rule?.[rule.type]

const functionVisitor = (visitor, name) =>
    typeof visitor.Function?.[name] === 'function' ? visitor.Function[name].bind(visitor.Function) : undefined

// Replaces the function tokens that `visitor.Function` names, in a rule's own values (not in its child
// rules, which are visited on their own). Gives the new value and whether anything changed.
const visitFunctions = (value, visitor, isRule = true) => {
    if (Array.isArray(value)) {
        let changed = false
        const out = value.map((item) => {
            const next = visitFunctions(item, visitor, false)
            changed ||= next.changed
            return next.value
        })
        return { value: out, changed }
    }
    if (value === null || typeof value !== 'object') return { value, changed: false }
    let changed = false
    const out = {}
    for (const [key, item] of Object.entries(value)) {
        if (isRule && key === 'value' && Array.isArray(item?.rules)) {
            const { rules, ...rest } = item
            const next = visitFunctions(rest, visitor, false)
            changed ||= next.changed
            out[key] = { ...next.value, rules }
            continue
        }
        const next = visitFunctions(item, visitor, false)
        changed ||= next.changed
        out[key] = next.value
    }
    const visit = out.type === 'function' ? functionVisitor(visitor, out.value?.name) : undefined
    return visit ? { value: visit(out.value), changed: true } : { value: out, changed }
}

// Visits `rules`. With `paths` (the place of each rule in the parsed stylesheet), a rule that no visitor
// changed comes back as `{ $keep: path, rules? }`, so that Rust keeps its own parsed value, as the npm
// package does: it turns only a visitor's return value back into Rust values.
const visitRules = (rules, visitor, paths) => {
    const out = []
    rules.forEach((rule, index) => {
        const path = paths?.concat(index)
        const visit = ruleVisitor(visitor, rule)
        const result = visit ? visit.call(visitor.Rule, rule) : undefined
        if (result === undefined) {
            const own = visitFunctions(rule, visitor)
            const children = Array.isArray(rule.value?.rules)
                ? visitRules(rule.value.rules, visitor, own.changed ? undefined : path)
                : undefined
            if (path && !own.changed) {
                out.push(children ? { $keep: path, rules: children } : { $keep: path })
            } else {
                if (children) own.value.value.rules = children
                out.push(own.value)
            }
            return
        }
        for (const replaced of Array.isArray(result) ? result : [result]) {
            const next = visitFunctions(replaced, visitor).value
            if (Array.isArray(next.value?.rules)) next.value.rules = visitRules(next.value.rules, visitor, undefined)
            out.push(next)
        }
    })
    return out
}

// The npm package's visitor walk, on the AST as JSON: `StyleSheet` first; for each rule the `Rule`
// visitor (a function, or an object keyed by rule type) before the rule's children; a returned rule or
// list of rules takes its place and its children are visited; `Function` visitors (keyed by name)
// replace function tokens. With `keep`, unchanged rules come back as `$keep` references (see above).
export const visitStyleSheet = (stylesheet, visitor, keep = false) => {
    visitor.StyleSheet?.(stylesheet)
    stylesheet.rules = visitRules(stylesheet.rules, visitor, keep ? [] : undefined)
    return stylesheet
}

// The npm form of the AST (native) writes NaN, which JSON has not, as the string "\0NaN": no CSS text holds
// U+0000, because the CSS parser replaces it.
const NAN_MARK = '\u0000NaN'
const withNaN = (_, value) => (value === NAN_MARK ? NaN : value)

// `transform` as uniwind's theme scan and its native style compiler call it: a visitor and
// `analyzeDependencies`; the code is not used.
export const transform = (options) => {
    const text = __parseCss(String(options.code))
    const parsed = text.includes('"\\u0000NaN"') ? JSON.parse(text, withNaN) : JSON.parse(text)
    if (parsed.error) throw new Error(`lightningcss: ${parsed.error}`)
    const stylesheet = visitStyleSheet(parsed, options.visitor ?? {})
    const dependencies = options.analyzeDependencies
        ? stylesheet.rules.filter((rule) => rule.type === 'import').map((rule) => ({ type: 'import', url: rule.value.url }))
        : undefined
    return { code: String(options.code), dependencies }
}
export default { transform, visitStyleSheet }
