// An entry of `fbtest.echo` that only the pool of a set with this package has.
import { registries } from 'ferrobase:server'

registries.provide('fbtest.echo', (input: { text: string }) => ({ text: 'echoer:' + input.text }))
