// The registries of the test package fbtest.
declare module 'ferrobase:server' {
    interface Registries {
        'fbtest.labels': string
        'fbtest.echo': RegistryFunction<{ text: string }, { text: string }>
    }
}
