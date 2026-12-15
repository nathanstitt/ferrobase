// A registry that the core does not declare: `Registries` has no member, so no name is valid.
import { registries } from 'ferrobase:server'

registries.provide('search.sources', []) // error here
