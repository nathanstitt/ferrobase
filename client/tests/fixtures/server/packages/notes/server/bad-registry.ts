// A registry that the core does not declare: `Registries` has only the core registry `ferrobase.audit`.
import { registries } from 'ferrobase:server'

registries.provide('search.sources', []) // error here
