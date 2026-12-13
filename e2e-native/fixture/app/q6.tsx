// uniwind on native beyond nine classes. Every class string is a literal (Tailwind's scanner
// reads the source). The screen logs, with console.error (a release build writes it to os_log / logcat):
//   Q6 boot id=<n>                          once per JS context (a reload makes a new id)
//   Q6 theme <name> adaptive=<bool> boot=<n> renders=<n>
//   Q6 style <probe> theme=<name> <json>    the style that uniwind's runtime resolves for the probe's classes
//   Q6 layout <probe> w=<w> h=<h>           onLayout of the element (a class that changes size shows here)
//   Q6 window w=<w> h=<h>                   the window size (the breakpoint md: is 768)
// The texts `scheme:<light|dark>` and `md:<yes|no>` let a flow wait until the app has a new system setting.
import { useEffect, useRef } from 'react'
import { type LayoutChangeEvent, Pressable, Text, useColorScheme, useWindowDimensions, View } from 'react-native'
import { Uniwind, useResolveClassNames, useUniwind } from 'uniwind'

const g = globalThis as { __q6boot?: number }
g.__q6boot ??= Math.floor(Math.random() * 1e9)
const BOOT = g.__q6boot
const log = (message: string) => console.error(`Q6 ${message}`)
log(`boot id=${BOOT}`)

const C = {
    root: 'flex-1 bg-surface px-4 pt-16 pb-4 gap-3',
    title: 'text-2xl font-bold text-ink tracking-tight',
    sub: 'text-sm text-gray-500 dark:text-gray-400 italic',
    card: 'relative rounded-2xl border-2 border-brand bg-white dark:bg-slate-800 p-4 overflow-hidden',
    row: 'flex-row items-center justify-between gap-2 mt-2',
    boxA: 'w-16 h-16 rounded-lg bg-red-500 opacity-75',
    boxB: 'w-12 h-12 rounded-md bg-emerald-500 rotate-45',
    boxC: 'size-10 rounded-full bg-amber-400 scale-110',
    badge: 'absolute top-1 right-1 px-2 py-0.5 rounded-md bg-ink',
    badgeText: 'text-xs font-semibold text-surface uppercase',
    body: 'text-base leading-6 text-ink text-center underline',
    press: 'w-40 h-12 items-center justify-center rounded-xl bg-brand active:bg-amber-500 active:w-56',
    pressText: 'text-white font-medium',
    disabled: 'w-40 h-12 items-center justify-center rounded-xl bg-blue-600 disabled:bg-gray-400 disabled:opacity-40 disabled:w-32',
    bp: 'w-20 h-8 bg-pink-500 md:w-64 md:bg-violet-600',
    probeRow: 'flex-row gap-2',
    // a platform variant: 48 wide on iOS, 56 on Android
    plat: 'w-10 h-6 bg-teal-500 ios:w-12 android:w-14',
    // calc() with units: 2rem + 6px = 38
    calc: 'h-6 w-[calc(2rem+6px)] bg-orange-500',
    border: 'self-start border border-dashed border-gray-300 ml-3 pl-3 pr-4 py-1',
    themeRow: 'flex-row flex-wrap gap-2',
    themeBtn: 'px-3 py-2 rounded-md bg-gray-200 dark:bg-gray-700 border border-gray-400',
    themeBtnText: 'text-ink text-xs',
} as const

type Probe = keyof typeof C

function StyleLog({ probe, theme }: { probe: Probe; theme: string }) {
    const style = useResolveClassNames(C[probe])
    const json = JSON.stringify(style)
    useEffect(() => {
        log(`style ${probe} theme=${theme} ${json}`)
    }, [probe, theme, json])
    return null
}

const onLayout = (probe: string) => (event: LayoutChangeEvent) => {
    const { width, height } = event.nativeEvent.layout
    log(`layout ${probe} w=${Math.round(width)} h=${Math.round(height)}`)
}

const THEMES = ['light', 'dark', 'ocean', 'sunset', 'system'] as const

export default function Q6() {
    const { theme, hasAdaptiveThemes } = useUniwind()
    const renders = useRef(0)
    renders.current += 1
    const { width, height } = useWindowDimensions()
    // The device's colour scheme, shown so that a flow can wait until the app has the new system setting.
    const scheme = useColorScheme()
    useEffect(() => {
        log(`theme ${theme} adaptive=${hasAdaptiveThemes} boot=${BOOT} renders=${renders.current}`)
    }, [theme, hasAdaptiveThemes])
    useEffect(() => {
        log(`window w=${Math.round(width)} h=${Math.round(height)}`)
    }, [width, height])
    return (
        <View testID="q6-root" nativeID="MARKER_Q6" className={C.root} onLayout={onLayout('root')}>
            {(Object.keys(C) as Probe[]).map((probe) => (
                <StyleLog key={probe} probe={probe} theme={theme} />
            ))}
            <Text testID="q6-title" className={C.title}>
                uniwind on native
            </Text>
            <Text testID="q6-sub" className={C.sub}>{`theme: ${theme}`}</Text>
            <Text testID="q6-scheme">{`scheme:${String(scheme)}`}</Text>
            <Text testID="q6-md">{`md:${width >= 768 ? 'yes' : 'no'}`}</Text>
            <View testID="q6-bp" className={C.bp} onLayout={onLayout('bp')} />
            <View className={C.probeRow}>
                <View testID="q6-plat" className={C.plat} onLayout={onLayout('plat')} />
                <View testID="q6-calc" className={C.calc} onLayout={onLayout('calc')} />
            </View>
            <View testID="q6-card" className={C.card} onLayout={onLayout('card')}>
                <View className={C.badge}>
                    <Text className={C.badgeText}>badge</Text>
                </View>
                <View className={C.row}>
                    <View testID="q6-boxA" className={C.boxA} onLayout={onLayout('boxA')} />
                    <View testID="q6-boxB" className={C.boxB} onLayout={onLayout('boxB')} />
                    <View testID="q6-boxC" className={C.boxC} onLayout={onLayout('boxC')} />
                </View>
                <Text testID="q6-body" className={C.body}>
                    Forty classes and four themes
                </Text>
                {/* Control: no uniwind class; plain React Native style that changes colour with the theme. */}
                <Text
                    testID="q6-plain"
                    style={{ color: theme === 'light' ? '#111827' : '#9a3412', textDecorationLine: 'underline', textAlign: 'center' }}
                >
                    plain style, underline
                </Text>
            </View>
            <Pressable
                testID="q6-press"
                className={C.press}
                onLayout={onLayout('press')}
                onPressIn={() => log('press in')}
                onPressOut={() => log('press out')}
            >
                <Text className={C.pressText}>Press and hold</Text>
            </Pressable>
            <Pressable testID="q6-disabled" disabled className={C.disabled} onLayout={onLayout('disabled')}>
                <Text className={C.pressText}>Disabled</Text>
            </Pressable>
            <View testID="q6-border" className={C.border} onLayout={onLayout('border')}>
                <Text className={C.themeBtnText}>dashed border</Text>
            </View>
            <View className={C.themeRow}>
                {THEMES.map((name) => (
                    <Pressable key={name} testID={`q6-theme-${name}`} className={C.themeBtn} onPress={() => Uniwind.setTheme(name)}>
                        <Text className={C.themeBtnText}>{name}</Text>
                    </Pressable>
                ))}
            </View>
        </View>
    )
}
